use super::*;
use crate::{
    compile_clip_effect_graph, data_plane::PlaneKind, instantiate_effect_node,
    lower_effect_graph_to_gpu_pipeline, AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy,
    AuxiliaryResolution, AuxiliaryRole, AuxiliarySampling, EffectExecutionSession,
    EffectFloatFrameView, EffectFrameExtent, EffectGpuSpatialPass, EffectGpuStage,
    EffectProcessorControl, EffectValueFormat, EffectWorkingPrecision,
};
use mondrian_core::{
    AssetId, ColorFrameAlpha, ImageSampling, TimelineTime, VisualSourceRetime, WorkingColorSpace,
};

const SPACE: WorkingColorSpace = WorkingColorSpace::LinearRec709;

fn set(node: &mut EffectNode, key: &str, value: PropertyValue) {
    node.set_static_value_by_parameter(&EffectType::Fog3D.parameter_id(key).unwrap(), value)
        .unwrap();
}

fn view(pixels: &[[f32; 4]]) -> EffectFloatFrameView<'_> {
    EffectFloatFrameView::new(
        EffectFrameExtent::new(pixels.len() as u32, 1),
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        ),
        ImageSampling::UNIT_SQUARE,
        pixels,
    )
}

fn input(slot: u32, pixels: &[[f32; 4]]) -> AuxiliaryFloatInput<'_> {
    AuxiliaryFloatInput {
        slot,
        raster: AuxiliaryFloatFrame::new(
            view(pixels),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ),
    }
}

#[test]
fn fog_3d_native_depth_infinity_invalid_samples_and_transparent_background() {
    let mut node = instantiate_effect_node(EffectType::Fog3D).unwrap();
    assert_eq!(node.properties.iter().count(), 8);
    let primary = [
        [0., 0., 0., 1.],
        [0., 0., 0., 1.],
        [2., -0.5, 0., 0.],
        [0., 0., 0., 0.],
        [0., 0., 0., 0.5],
    ];
    let depth = [
        [0., 0., 0., 1.],
        [0., 1., 0., 1.],
        [0.; 4],
        [0., 0., 0., 1.],
        [2., 0., 0., 1.],
    ];
    for bg in [0., 0.5, 1.] {
        set(&mut node, "fog_background", PropertyValue::Float(bg));
        let graph =
            compile_clip_effect_graph(std::slice::from_ref(&node), &[], TimelineTime::ZERO, SPACE)
                .unwrap();
        assert!(graph.uses_source_grid_observation());
        assert_eq!(
            graph.image_scale_requirement(),
            crate::EffectImageScaleRequirement::Unit
        );
        assert_eq!(graph.data_plane_binding(0).unwrap().1, PlaneKind::FogDepth);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::Fog3D { slots, .. }, ..
        }] = pipeline.stages()
        else {
            panic!("missing fog pass");
        };
        assert_eq!(slots.as_ref(), [Some(0), None]);
        let execute = |inputs: &[AuxiliaryFloatInput<'_>]| {
            EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
                view(&primary),
                &graph,
                0,
                inputs,
                &mut EffectProcessorControl::uncancelled(),
            )
        };
        assert!(execute(&[]).is_err());
        let output = execute(&[input(0, &depth)]).unwrap();
        let pixels = output.pixels();
        assert_eq!(pixels[0], primary[0]);
        assert_eq!(pixels[1], [1.; 4]);
        assert_eq!(pixels[2], primary[2]);
        assert_eq!(pixels[3], if bg == 0. { [0.; 4] } else { [1., 1., 1., bg] });
        assert_eq!(pixels[4], [1., 1., 1., 0.5 + 0.5 * bg]);
    }
}

#[test]
fn fog_3d_independent_retimed_gradient_binds_once_and_filters_associated_color() {
    let mut node = instantiate_effect_node(EffectType::Fog3D).unwrap();
    let offset = TimelineTime::new(-1, 12).unwrap();
    let reference = VisualSourceReference::Asset {
        asset_id: AssetId::new(),
        retime: VisualSourceRetime { time_offset: offset, ..Default::default() },
    };
    set(
        &mut node,
        "gradient_layer",
        PropertyValue::VisualSource(reference),
    );
    set(&mut node, "layer_contribution", PropertyValue::Float(100.));
    let program = crate::PreparedEffectProgram::prepare(&[node], &[], SPACE).unwrap();
    let graph = program.evaluate(TimelineTime::ONE).unwrap();
    assert!(!graph.requires_primary_temporal_execution());
    let [depth, gradient] = graph.auxiliary_inputs() else {
        panic!("two ports");
    };
    assert_eq!(
        (depth.role(), depth.sampling(), depth.time_offset()),
        (
            AuxiliaryRole::Map,
            AuxiliarySampling::PRIMARY_GRID_NEAREST_CLAMP,
            TimelineTime::ZERO
        )
    );
    assert_eq!(
        (gradient.role(), gradient.sampling(), gradient.time_offset()),
        (
            AuxiliaryRole::Layer,
            AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            offset
        )
    );
    assert_eq!(
        graph.data_plane_binding(depth.slot()).unwrap().1,
        PlaneKind::FogDepth
    );
    assert!(graph.data_plane_binding(gradient.slot()).is_none());
    assert_eq!(
        graph.stage_bindings()[0].auxiliary_sources()[0].reference(),
        reference
    );
    let plane = [[1., 0., 0., 1.]];
    let tint = [[3., -1., 1., 1.], [1000., 500., -100., 0.]];
    let source = [[0., 0., 0., 1.]];
    let execute = |bindings: &[AuxiliaryFloatInput<'_>]| {
        EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
            view(&source),
            &graph,
            0,
            bindings,
            &mut EffectProcessorControl::uncancelled(),
        )
    };
    assert!(execute(&[input(0, &plane)]).is_err());
    let out = execute(&[input(1, &tint), input(0, &plane)]).unwrap();
    assert_eq!(out.pixels(), &[[2., 0., 1., 1.]]);
}

#[test]
fn fog_3d_rejects_missing_depth_and_an_affine_data_input() {
    let grade = Fog3DGrade::new(Fog3DParameters::default()).unwrap();
    let mut builder = EffectGraphBuilderState::new();
    builder.append_multi_source(crate::MultiSourceEffect::Fog3D(grade), [None, None]);
    assert!(crate::compile_reference_render_graph(builder.finish()).is_none());
    let samples = [[1., 0., 0., 1.]];
    let mut transformed = input(0, &samples).raster;
    transformed.transform = [1., 0., 0.1, 0., 1., 0.];
    assert!(crate::fog3d::fog3d_frame_f32(view(&samples), transformed, None, grade).is_err());
    for v in [f32::NAN, -1., 101.] {
        assert!(Fog3DGrade::new(Fog3DParameters { scattering: v, ..Default::default() }).is_err());
    }
}
