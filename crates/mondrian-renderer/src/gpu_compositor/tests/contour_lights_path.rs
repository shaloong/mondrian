use super::*;
use mondrian_core::{
    mask_data::{MaskParticipation, MaskShapeInterpolation},
    PropertyValue, TimelineTime,
};
use mondrian_effects::{
    BezierPoint, EffectType, MaskComponent, MaskEvaluation, MaskShape, PreparedEffectProgram,
};

fn paths() -> Vec<MaskComponent> {
    let rectangle = |x| MaskShape::Rectangle {
        x,
        y: 0.125,
        width: 0.75,
        height: 0.75,
        corner_radius: 0.,
    };
    let mut paths = [
        rectangle(0.125),
        MaskShape::Ellipse {
            center: glam::Vec2::splat(0.5),
            radii: glam::Vec2::new(0.35, 0.48),
        },
        MaskShape::Path {
            closed: false,
            // A shared pixel center has two exact nearest projections with
            // different opacities. The smaller local parameter must win.
            points: [(0., 0.), (1., 1.), (1., 0.), (0., 1.)]
                .map(|(x, y)| BezierPoint::new(glam::Vec2::new(x, y)))
                .into(),
        },
    ]
    .into_iter()
    .map(|shape| {
        let mut path = MaskComponent::new(
            "Outline".into(),
            MaskEvaluation { shape, ..Default::default() },
        );
        path.participation = MaskParticipation::EffectOnly;
        path
    })
    .collect::<Vec<_>>();
    paths[0].set_shape_animation_enabled(true, TimelineTime::ZERO).unwrap();
    paths[0]
        .write_shape(
            TimelineTime::ONE,
            rectangle(0.25),
            MaskShapeInterpolation::Hold,
        )
        .unwrap();
    paths
}

#[test]
fn spatial_chain_contour_lights_path_projects_stable_authored_dashes_on_device() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("physical GPU required for dashed paths");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let masks = paths();
    for (blend, segments, rotation, random, width, hardness, selected) in [
        ("1", 1, 0., false, 2., 1., 3),
        ("2", 32, 0., true, 2., 0., 0),
        ("3", 250, -43.75, true, 5.25, 0.5, 0),
        ("4", 7, 22., false, 14., 0.75, 2),
        ("1", 19, 0., true, 0.5, 0., 0),
        ("2", 3, 0., false, 100., 1., 1),
    ] {
        let kind = EffectType::ContourLights;
        let mut effect = mondrian_effects::instantiate_effect_node(kind.clone()).unwrap();
        for (key, value) in [
            ("stroke", PropertyValue::Enum("2".into())),
            (
                "render",
                PropertyValue::Enum(if selected == 0 { "2" } else { "1" }.into()),
            ),
            ("selected_contour", PropertyValue::Int(selected.max(1))),
            ("blend_mode", PropertyValue::Enum(blend.into())),
            ("segments", PropertyValue::Int(segments)),
            (
                "segment_distribution",
                PropertyValue::Enum(if random { "2" } else { "1" }.into()),
            ),
            (
                "length",
                PropertyValue::Double(if random { 0.8 } else { 1. }),
            ),
            (
                "path",
                PropertyValue::Double(if random { -4.2 } else { 0. }),
            ),
            (
                "random_phase",
                PropertyValue::Double(if random { 1. } else { 0. }),
            ),
            ("random_seed", PropertyValue::Int(911)),
            ("rotation", PropertyValue::Double(rotation)),
            ("width", PropertyValue::Double(width)),
            ("hardness", PropertyValue::Double(hardness)),
            (
                "mid_opacity",
                PropertyValue::Double(if random { -1. } else { 0.5 }),
            ),
            (
                "mid_position",
                PropertyValue::Double(if random { 0.001 } else { 0.999 }),
            ),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let program =
            PreparedEffectProgram::prepare(&[effect], &masks, WorkingColorSpace::LinearRec709)
                .unwrap();
        let graph = program
            .evaluate(if random {
                TimelineTime::ONE
            } else {
                TimelineTime::ZERO
            })
            .unwrap();
        assert!(graph.auxiliary_inputs().is_empty());
        super::spatial_parity::compare_compiled(
            &context,
            EffectFrameExtent::new(127, 73),
            &graph,
            1,
            true,
            |plan| {
                assert_eq!(plan.spatial_passes, 1);
                assert_eq!(plan.point_stages, 0);
                let crate::mask_path_stroke_gpu::StrokeLayout::Dashes(layout) =
                    plan.mask_path_strokes[&0].as_ref()
                else {
                    panic!("expected retained dash geometry");
                };
                assert!(!layout.is_empty());
                assert_eq!(
                    plan.scratch_bytes,
                    96 + std::mem::size_of_val(layout.tile_words()) as u64
                        + std::mem::size_of_val(layout.edge_words()) as u64
                );
                let limits = wgpu::Limits {
                    max_storage_buffers_per_shader_stage: 1,
                    ..wgpu::Limits::default()
                };
                assert!(crate::mask_path_stroke_gpu::check_limits(
                    &plan.mask_path_strokes[&0],
                    &limits
                )
                .is_err());
            },
        );
    }
}
