use super::surface_scene::{compare_composition, physical_device};
use super::*;
use mondrian_core::{
    AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceReference, VisualSourceRetime,
    WorkingRgbaF32Frame,
};
use mondrian_effects::{
    compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
    AuxiliaryFloatFrame, AuxiliaryFloatInput, EffectExecutionSession, EffectProcessorControl,
    EffectType,
};

#[test]
fn spatial_chain_particle_texture_projects_layer_in_birth_order_for_all_blends() {
    let context = physical_device();
    let space = WorkingColorSpace::LinearRec709;
    let frame = |width, height, make: fn(u32) -> [f32; 4]| {
        CpuColorFrame::working(WorkingRgbaF32Frame {
            width,
            height,
            sampling: ImageSampling::UNIT_SQUARE,
            alpha: ColorFrameAlpha::StraightCoverage,
            color_space: space,
            data: (0..width * height).map(make).collect(),
        })
    };
    let primary = frame(39, 25, |i| [0.25, 0.35, 0.1 + (i % 13) as f32 * 0.05, 1.]);
    let picture = frame(9, 5, |i| match i % 7 {
        0 => [500., 0., 0., 0.],
        1 => [1.8, -0.125, 0.7, 0.35],
        _ => [0.02 * i as f32, 0.15, (i % 3) as f32 * 0.6, 0.7],
    });
    let transform = [0.87, 0.15, -0.04, -0.06, 1.02, 0.04];
    let input = AuxiliaryFloatInput {
        slot: 0,
        raster: AuxiliaryFloatFrame {
            frame: crate::timeline_auxiliary_frame_view(&picture),
            policy: AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
            transform,
        },
    };
    let source = crate::timeline_auxiliary_frame_view(&primary);
    for blend in ["add", "normal", "screen", "overlay"] {
        let kind = EffectType::ParticleSystem;
        let mut node = instantiate_effect_node(kind.clone()).unwrap();
        let mut set = |key: &str, value| {
            node.set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        };
        set("blend", PropertyValue::Enum(blend.into()));
        set(
            "texture_layer",
            PropertyValue::VisualSource(VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: VisualSourceRetime {
                    time_offset: TimelineTime::new(-1, 24).unwrap(),
                    ..Default::default()
                },
            }),
        );
        for (key, value) in [
            ("rate", 4.),
            ("speed", 6.),
            ("size", 19.),
            ("rotation", 33.5),
            ("rotation_random", 120.),
            ("color_variation", 24.),
        ] {
            set(key, PropertyValue::Float(value));
        }
        let graph = compile_clip_effect_graph(&[node], &[], TimelineTime::ONE, space).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph)
            .unwrap()
            .with_image_sampling(ImageSampling::UNIT_SQUARE);
        let expected = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                source,
                &graph,
                0,
                std::slice::from_ref(&input),
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert!(expected
            .pixels()
            .iter()
            .zip(source.pixels())
            .any(|(a, b)| (a[1] - b[1]).abs() > 0.01));
        assert!(expected.pixels().iter().all(|p| p[0].abs() < 20.));
        compare_composition(
            &context,
            &primary,
            &pipeline,
            [(0, &picture, transform)],
            expected.pixels(),
            1,
        );
    }
}
