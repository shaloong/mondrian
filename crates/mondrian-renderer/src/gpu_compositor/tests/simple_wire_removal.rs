use super::*;
use mondrian_effects::{
    EffectRenderOp, InvertChannels, SimpleWireRemovalGrade, SimpleWireRemovalStyle as Style,
};

#[test]
fn spatial_chain_simple_wire_removal_projects_point_and_tap_coordinates_to_preview_grids() {
    use mondrian_core::{PropertyValue, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        EffectGpuSpatialPass, EffectGpuStage, EffectProjectGeometry, EffectType,
        PreparedEffectProgram,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wire grid");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    let reference = EffectProjectGeometry::new(1920, 1080, SampleAspectRatio::SQUARE).unwrap();
    for (style, height) in [
        (Style::Displace, 540),
        (Style::Displace, 270),
        (Style::DisplaceHorizontal, 270),
        (Style::Fade, 270),
    ] {
        let kind = EffectType::SimpleWireRemoval;
        let mut effect = mondrian_effects::instantiate_effect_node_with_project_geometry(
            kind.clone(),
            reference,
        )
        .unwrap();
        for (key, value) in [
            ("removal_style", PropertyValue::Enum(style.as_key().into())),
            ("point_a_x", PropertyValue::Float(960.5)),
            ("point_a_y", PropertyValue::Float(541.5)),
            ("point_b_x", PropertyValue::Float(957.5)),
            ("point_b_y", PropertyValue::Float(537.5)),
            ("thickness", PropertyValue::Float(5.25)),
            ("mirror_blend", PropertyValue::Float(0.75)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        let program =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .unwrap();
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let plan = mondrian_effects::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::SimpleWireRemoval { grade },
            ..
        }] = plan.stages()
        else {
            panic!("wire grid requires a single pass")
        };
        let budget = crate::spatial_driver::gpu_spatial_chain_plan(&plan, 960, height).unwrap();
        assert_eq!(
            budget.scratch_bytes,
            64 + 40 * if height == 540 { 540 } else { 960 }
        );
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(960, height),
            EffectRenderOp::SimpleWireRemoval { grade: *grade, frame_shift: None },
            1,
            true,
            |dci| {
                assert_eq!(dci.scratch_bytes, 64 + 2160 * 40);
            },
        );
    }
}

#[test]
fn spatial_chain_simple_wire_removal_retains_surrounding_point_stages() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wire removal");
    assert!(matches!(
        context.adapter.get_info().device_type,
        wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
    ));
    for style in [Style::Fade, Style::Displace, Style::DisplaceHorizontal] {
        let grade =
            SimpleWireRemovalGrade::new([5.25, 3.5], [49.75, 31.], style, 6.25, 0.75, 0.8, 5)
                .unwrap();
        let repair = EffectRenderOp::SimpleWireRemoval { grade, frame_shift: None };
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(67, 41),
            repair.clone(),
            1,
            true,
            |plan| {
                assert_eq!(plan.scratch_bytes, 64 + 4096 * 40);
            },
        );
        let ops = [
            EffectRenderOp::BrightnessContrast {
                grade: mondrian_effects::BrightnessContrastGrade::new(12., 21., false).unwrap(),
            },
            repair,
            EffectRenderOp::Invert {
                channels: InvertChannels::Rgb,
                blend_with_original: 0.25,
            },
        ];
        super::spatial_parity::compare_graph(
            &context,
            EffectFrameExtent::new(113, 79),
            &ops,
            1,
            true,
            |plan| {
                assert_eq!(plan.point_stages, 2);
                assert_eq!(plan.scratch_bytes, 64 + 4096 * 40);
            },
        );
    }
}
