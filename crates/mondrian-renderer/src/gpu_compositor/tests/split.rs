use super::*;
use mondrian_effects::{EffectRenderOp, InvertChannels, SplitGrade};

#[test]
fn spatial_chain_split_covers_hard_seams_diagonals_and_empty_gaps() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for split");
    for (grade, visible, scanlines) in [
        (
            SplitGrade::new([0., 0.], [50., 50.], 2.).unwrap(),
            true,
            2160,
        ),
        (
            SplitGrade::opening([0., 25.], [62., 25.], 1.25).unwrap(),
            true,
            4096,
        ),
        (
            SplitGrade::opening([31.5, 0.], [31.5, 50.], 3.5).unwrap(),
            true,
            2160,
        ),
        (
            SplitGrade::opening([0., 0.], [50., 50.], 0.375).unwrap(),
            true,
            2160,
        ),
        (
            SplitGrade::opening([0., 25.], [62., 25.], 250.).unwrap(),
            false,
            4096,
        ),
    ] {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(63, 51),
            EffectRenderOp::Split { grade },
            1,
            visible,
            |plan| assert_eq!(plan.scratch_bytes, 32 * (3 + scanlines)),
        );
    }
    let grade = SplitGrade::opening([6900.125, 0.], [7291.375, 0.875], 0.375).unwrap();
    super::spatial_parity::compare(
        &context,
        EffectFrameExtent::new(8192, 2),
        EffectRenderOp::Split { grade },
        1,
        true,
        |plan| assert_eq!(plan.scratch_bytes, 32 * (3 + 4096)),
    );
}

#[test]
fn spatial_chain_split_projects_the_authored_line_between_point_effects() {
    use mondrian_core::{PropertyValue, SampleAspectRatio, TimelineTime};
    use mondrian_effects::{
        compile_clip_effect_graph, instantiate_effect_node_with_project_geometry,
        lower_effect_graph_to_gpu_pipeline, EffectGpuSpatialPass, EffectGpuStage,
        EffectProjectGeometry, EffectType,
    };
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for split");
    let geometry = EffectProjectGeometry::new(342, 399, SampleAspectRatio::SQUARE).unwrap();
    let kind = EffectType::Split;
    let mut node = instantiate_effect_node_with_project_geometry(kind.clone(), geometry).unwrap();
    node.set_static_value_by_parameter(
        &kind.parameter_id("split").unwrap(),
        PropertyValue::Float(4.25),
    )
    .unwrap();
    let graph = compile_clip_effect_graph(
        &[node],
        &[],
        TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [EffectGpuStage::Spatial { pass: EffectGpuSpatialPass::Split { grade }, .. }] =
        pipeline.stages()
    else {
        panic!("expected split");
    };
    let ops = [
        EffectRenderOp::BrightnessContrast {
            grade: mondrian_effects::BrightnessContrastGrade::new(40., 20., false).unwrap(),
        },
        EffectRenderOp::Split { grade: *grade },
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
