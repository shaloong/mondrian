use super::*;
use crate::EffectFrameExtent;
use crate::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    EffectGpuSpatialPass, EffectGpuStage, EffectType, PreparedEffectProgram,
};
use mondrian_core::{
    AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
    WorkingColorSpace,
};

fn flat() -> SurfaceParameters {
    SurfaceParameters {
        ambient: 100.,
        diffuse: 0.,
        specular: 0.,
        radius: 4.,
        offset: [4.5; 2],
        ..Default::default()
    }
}
fn view(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(9, 9),
        straight_format(),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}
fn render(p: SurfaceParameters, color: [f32; 4]) -> EffectFloatFrame {
    surface_map_frame_f32(view(&[color; 81]), None, SurfaceMapGrade::new(p).unwrap()).unwrap()
}

#[test]
fn analytical_silhouette_and_two_intersections_preserve_straight_color() {
    let color = [2., 0.25, 0.5, 0.5];
    let sphere = render(flat(), color);
    assert_eq!(sphere.pixels()[0], [0.; 4]);
    assert_eq!(sphere.pixels()[40], [2., 0.25, 0.5, 0.75]);
    assert_eq!(sphere.pixels()[44], [2., 0.25, 0.5, 0.375]);
    let cylinder = render(
        SurfaceParameters { shape: SurfaceShape::Cylinder, ..flat() },
        color,
    );
    assert_eq!(cylinder.pixels()[0], [2., 0.25, 0.5, 0.375]);
    for side in [SurfaceSide::Outside, SurfaceSide::Inside] {
        let single = render(SurfaceParameters { side, ..flat() }, color);
        assert_eq!(single.pixels()[40], color);
    }
    for p in [
        SurfaceParameters { radius: 0., ..flat() },
        SurfaceParameters { offset: [-10.; 2], ..flat() },
        SurfaceParameters {
            shape: SurfaceShape::Cylinder,
            rotation: [90., 0., 0.],
            ..flat()
        },
    ] {
        assert!(render(p, color).pixels().iter().all(|v| *v == [0.; 4]));
    }
}

#[test]
fn wrapped_longitude_filters_associated_texels_and_clamps_poles() {
    let data = [
        [1., 0., 0., 1.],
        [0., 99., 99., 0.],
        [0., 0., 1., 1.],
        [0., 0., 1., 1.],
    ];
    let texture = Texture { pixels: &data, width: 2, height: 2 };
    assert_eq!(texture.sample(Vec2::ZERO), Vec4::new(0.5, 0., 0., 0.5));
    assert_eq!(texture.sample(Vec2::X), texture.sample(Vec2::ZERO));
    assert_eq!(texture.sample(Vec2::Y), Vec4::new(0., 0., 1., 1.));
    assert_eq!(direction_uv(Vec3::Y), Vec2::new(0.5, 0.));
    assert_eq!(direction_uv(-Vec3::Y), Vec2::new(0.5, 1.));
    assert_eq!(direction_uv(Vec3::Z), Vec2::splat(0.5));
}

#[test]
fn rotation_order_is_observable_and_six_bases_are_orthogonal() {
    let mut poses = Vec::new();
    for order in [
        RotationOrder::Xyz,
        RotationOrder::Xzy,
        RotationOrder::Yxz,
        RotationOrder::Yzx,
        RotationOrder::Zxy,
        RotationOrder::Zyx,
    ] {
        let grade =
            SurfaceMapGrade::new(SurfaceParameters { order, rotation: [15., 32., 77.], ..flat() })
                .unwrap();
        let c = grade.gpu_controls(
            EffectRasterBounds::from_extent(EffectFrameExtent::new(9, 9)),
            ImageSampling::UNIT_SQUARE,
            None,
        );
        let axis = |i: usize| Vec4::from_array(c[i]).truncate();
        assert!(axis(0).cross(axis(1)).distance(axis(2)) < 1e-6);
        assert!(!poses.contains(&c[..3].to_vec()));
        poses.push(c[..3].to_vec());
    }
}

#[test]
fn internal_occlusion_falloff_and_reflections_use_actual_coverage() {
    let color = [1., 0., 0., 1.];
    let p = SurfaceParameters {
        ambient: 0.,
        diffuse: 100.,
        side: SurfaceSide::Inside,
        light_height: 100.,
        ..flat()
    };
    assert!(render(p, color).pixels()[40][0] > 0.98);
    assert_eq!(
        render(SurfaceParameters { internal_shadows: true, ..p }, color).pixels()[40],
        [0., 0., 0., 1.]
    );
    let env = [[0., 0., 2., 0.5]; 2];
    let map = AuxiliaryFloatFrame::new(
        EffectFloatFrameView::new(
            EffectFrameExtent::new(2, 1),
            straight_format(),
            ImageSampling::UNIT_SQUARE,
            &env,
        ),
        crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
    );
    let grade = SurfaceMapGrade::new(SurfaceParameters { reflective: 100., ..flat() }).unwrap();
    let reflected = surface_map_frame_f32(view(&[color; 81]), Some(map), grade).unwrap();
    assert_eq!(reflected.pixels()[40], [0.5, 0., 1., 1.]);
    let edge = render(
        SurfaceParameters {
            transparency_falloff: true,
            side: SurfaceSide::Outside,
            ..flat()
        },
        [0.5; 4],
    );
    assert!(edge.pixels()[43][3] > edge.pixels()[40][3]);
    assert!(render(flat(), [1., 9., 1., 0.]).pixels().iter().all(|v| *v == [0.; 4]));
}

#[test]
fn controls_reject_non_finite_and_invalid_material_ranges() {
    for p in [
        SurfaceParameters { roughness: 0., ..flat() },
        SurfaceParameters { light_height: -101., ..flat() },
        SurfaceParameters { radius: 10001., ..flat() },
        SurfaceParameters { offset: [f32::INFINITY, 2.], ..flat() },
        SurfaceParameters { rotation: [0., 0., f32::NAN], ..flat() },
    ] {
        assert!(SurfaceMapGrade::new(p).is_err());
    }
}

#[test]
fn surface_graph_only_reserves_a_source_for_visible_reflection() {
    let kind = EffectType::SurfaceMap;
    let asset = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    };
    let clip = VisualSourceReference::Clip { clip_id: ClipId::new(), retime: Default::default() };
    let seq = VisualSourceReference::Sequence {
        sequence_id: SequenceId::new(),
        retime: Default::default(),
    };
    let mut pixel_graphs = std::collections::HashSet::new();
    let mut bound_graphs = std::collections::HashSet::new();
    let mut map_graph = None;
    for (reference, amount, radius, slot) in [
        (asset, 0., 4., None),
        (asset, 50., 0., None),
        (asset, 50., 4., Some(0)),
        (clip, 50., 4., Some(0)),
        (seq, 50., 4., Some(0)),
        (VisualSourceReference::Unbound, 50., 4., None),
    ] {
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 21);
        for (key, value) in [
            ("reflection_map", PropertyValue::VisualSource(reference)),
            ("reflective", PropertyValue::Float(amount)),
            ("radius", PropertyValue::Float(radius)),
            ("shape", PropertyValue::Enum("cylinder".into())),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let graph = compile_clip_effect_graph(
            &[effect],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let identity = graph.semantic_fingerprint();
        // A frozen source address belongs to the host binding. Only the slot
        // and its sampling contract participate in the pixel program.
        let binding = graph.auxiliary_source_binding(0).map(|b| b.reference());
        assert_eq!(binding, slot.map(|_| reference));
        assert!(bound_graphs.insert((identity, binding)));
        if slot.is_some() {
            assert_eq!(*map_graph.get_or_insert(identity), identity);
        }
        pixel_graphs.insert(identity);
        let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert!(plan.requires_image_sampling());
        assert_eq!(graph.auxiliary_inputs().len(), usize::from(slot.is_some()));
        if slot.is_some() {
            assert_eq!(
                graph.auxiliary_inputs()[0].role(),
                crate::AuxiliaryRole::Map
            );
        }
        assert!(
            matches!(plan.stages(),[EffectGpuStage::Spatial{pass:EffectGpuSpatialPass::SurfaceMap{external_slot,..},..}] if *external_slot==slot)
        );
    }
    assert_eq!(pixel_graphs.len(), 4);
    assert_eq!(bound_graphs.len(), 6);
}

#[test]
fn surface_cache_tracks_the_frozen_environment_pixels() {
    let kind = EffectType::SurfaceMap;
    let mut effect = instantiate_effect_node(kind.clone()).unwrap();
    for (key, value) in [
        (
            "reflection_map",
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: Default::default(),
            }),
        ),
        ("reflective", PropertyValue::Float(100.0)),
        ("radius", PropertyValue::Float(4.0)),
        ("offset", PropertyValue::Vec2([4.5; 2].into())),
    ] {
        effect
            .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
            .unwrap();
    }
    let graph = compile_clip_effect_graph(
        &[effect],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let primary = [[0.0, 1.0, 0.0, 1.0]; 81];
    let red = [2.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let mut session = crate::EffectExecutionSession::default();
    for color in [red, blue, red] {
        let pixels = [color; 81];
        let input = crate::AuxiliaryFloatInput {
            slot: 0,
            raster: AuxiliaryFloatFrame::new(view(&pixels), crate::AuxiliaryPolicy::MATCH_PRIMARY),
        };
        let output = session
            .apply_compiled_rgba_f32_with_auxiliary(
                view(&primary),
                &graph,
                0,
                &[input],
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output.pixels()[40], color);
    }
    assert_eq!(session.diagnostics().cache_entries, 2);
}

#[test]
fn surface_requires_bound_environment_in_strict_execution_and_reports_preview_fallback() {
    let kind = EffectType::SurfaceMap;
    let parameter = kind.parameter_id("reflection_map").unwrap();

    let depth = kind.parameter_id("reflective").unwrap();
    let reference = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: Default::default(),
    };
    let mut effect = instantiate_effect_node(kind).unwrap();
    for (id, value) in [
        (&parameter, PropertyValue::VisualSource(reference)),
        (&depth, PropertyValue::Float(30.0)),
    ] {
        effect.set_static_value_by_parameter(id, value).unwrap();
    }
    let time = TimelineTime::ZERO;
    let space = WorkingColorSpace::LinearRec709;
    let strict =
        compile_clip_effect_graph(std::slice::from_ref(&effect), &[], time, space).unwrap();
    let pixels = [[0.4, 0.5, 0.6, 0.7]];
    let raster = EffectFloatFrameView::new(
        EffectFrameExtent::new(1, 1),
        straight_format(),
        ImageSampling::UNIT_SQUARE,
        &pixels,
    );
    assert!(matches!(
        crate::apply_compiled_effect_graph_rgba_f32(raster, &strict, 0),
        Err(EffectFloatExecutionError::AuxiliaryInput(
            crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 0 }
        ))
    ));
    let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(
        std::slice::from_ref(&effect),
        &[],
        space,
    )
    .unwrap()
    .evaluate_auxiliary_preview(time, &[reference])
    .unwrap();
    let fallback = preview.auxiliary_preview_fallbacks().next().unwrap();
    assert_eq!(fallback.effect_id(), effect.id);
    assert_eq!(fallback.parameter_id(), &parameter);
    assert_eq!(fallback.reference(), reference);
    assert_eq!(
        crate::apply_compiled_effect_graph_rgba_f32(raster, &preview, 0)
            .unwrap()
            .pixels(),
        pixels
    );
}
