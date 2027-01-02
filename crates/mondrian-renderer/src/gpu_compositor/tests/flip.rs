use super::*;
use mondrian_effects::{EffectRenderOp, FlipAxis, FlipGrade};

#[test]
fn spatial_chain_flip_matches_cpu_on_actual_grids_and_fractional_axes() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for flip parity");
    let compare = |width, height, grade| {
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(width, height),
            EffectRenderOp::Flip { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, 80);
            },
        );
    };
    let project = mondrian_effects::EffectProjectGeometry::new(
        1920,
        1080,
        mondrian_core::SampleAspectRatio::SQUARE,
    )
    .unwrap();
    let node = mondrian_effects::instantiate_effect_node_with_project_geometry(
        mondrian_effects::EffectType::Flip,
        project,
    )
    .unwrap();
    let graph = mondrian_effects::compile_clip_effect_graph(
        &[node],
        &[],
        mondrian_core::TimelineTime::ZERO,
        WorkingColorSpace::LinearRec709,
    )
    .unwrap();
    let pipeline = mondrian_effects::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
    let [mondrian_effects::EffectGpuStage::Spatial {
        pass: EffectGpuSpatialPass::Flip { grade },
        ..
    }] = pipeline.stages()
    else {
        panic!("missing project flip");
    };
    assert!(grade.is_frame_permutation());
    compare(80, 41, *grade);
    for (w, h, axis, c, mix) in [
        (27, 32, FlipAxis::Horizontal, [0., 15.5], 100.),
        (1, 31, FlipAxis::Horizontal, [128., 10.15], 68.),
        (95, 1, FlipAxis::Vertical, [52.83, 0.], 100.),
        (64, 48, FlipAxis::Both, [31.5, 23.5], 100.),
        (39, 25, FlipAxis::Both, [14.125, 13.875], 37.),
        (17, 43, FlipAxis::Both, [-1_000_000., 1_000_000.], 100.),
        (8192, 3, FlipAxis::Both, [4319.876, 0.175], 99.75),
    ] {
        compare(w, h, FlipGrade::new(axis, c, mix).unwrap());
    }
}
