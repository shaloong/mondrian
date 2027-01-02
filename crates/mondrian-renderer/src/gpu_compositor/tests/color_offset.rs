use super::*;
use mondrian_effects::{ColorOffsetGrade, ColorOffsetOverflow, EffectRenderOp, InvertChannels};

#[test]
fn spatial_chain_color_offset_resolves_every_overflow_mode_and_large_columns() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for colour offset");
    for overflow in ColorOffsetOverflow::ALL {
        for (width, height, phases) in [
            (107, 31, [1_000_000. - 0.0625, -1_000_000. + 0.125, 1.5]),
            (8192, 1, [1.000013, -2.000027, 0.499988]),
        ] {
            let grade = ColorOffsetGrade::new(phases, overflow).unwrap();
            super::spatial_parity::compare(
                &context,
                EffectFrameExtent::new(width, height),
                EffectRenderOp::ColorOffset { grade },
                1,
                true,
                |plan| assert_eq!(plan.scratch_bytes, 80),
            );
        }
    }
}

#[test]
fn spatial_chain_color_offset_uses_the_saved_sampling_version_between_point_stages() {
    use mondrian_core::{PropertyValue, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        compile_clip_effect_graph, instantiate_effect_node,
        instantiate_effect_node_with_project_geometry, lower_effect_graph_to_gpu_pipeline,
        EffectGpuSpatialPass, EffectGpuStage, EffectProjectGeometry, EffectType,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for colour offset");
    let kind = EffectType::ColorOffset;
    let project = EffectProjectGeometry::new(342, 266, SampleAspectRatio::SQUARE).unwrap();
    for (geometry, legacy) in [(None, false), (None, true), (Some(project), false)] {
        let mut node = match geometry {
            Some(grid) => {
                instantiate_effect_node_with_project_geometry(kind.clone(), grid).unwrap()
            }
            None => instantiate_effect_node(kind.clone()).unwrap(),
        };
        node.set_static_value_by_parameter(
            &kind.parameter_id("red_phase").unwrap(),
            PropertyValue::Float(0.5),
        )
        .unwrap();
        if legacy {
            node.params = serde_json::json!({});
        }
        let graph = compile_clip_effect_graph(
            std::slice::from_ref(&node),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::ColorOffset { grade }, ..
        }] = pipeline.stages()
        else {
            panic!("expected one colour offset");
        };
        let controls = grade.gpu_controls_for_width(171);
        assert_eq!(controls[1][3], if legacy { 0. } else { 1. });
        assert_eq!(controls[1][0], if geometry.is_some() { 0.25 } else { 0.5 });
        let ops = [
            EffectRenderOp::BrightnessContrast {
                grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
            },
            EffectRenderOp::ColorOffset { grade: *grade },
            EffectRenderOp::Invert {
                channels: InvertChannels::Rgb,
                blend_with_original: 0.25,
            },
        ];
        super::spatial_parity::compare_graph(
            &context,
            EffectFrameExtent::new(171, 133),
            &ops,
            1,
            true,
            |plan| assert_eq!(plan.point_stages, 2),
        );
    }
}
