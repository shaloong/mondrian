use super::*;
use mondrian_effects::{
    EffectRenderOp, LensDistortionDirection, LensDistortionGrade, LensDistortionResize,
};

#[test]
fn spatial_chain_lens_distortion_executes_both_projections_in_one_draw() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for lens distortion");
    for (i, resize) in LensDistortionResize::ALL.into_iter().enumerate() {
        for invert in [false, true] {
            let grade = LensDistortionGrade::new(
                [137., 118., 83., 90.][i],
                invert,
                LensDistortionDirection::ALL[i % 3],
                [61.25, 36.125],
                i != 2,
                resize,
            )
            .unwrap();
            super::spatial_parity::compare(
                &context,
                EffectFrameExtent::new(137, 79),
                EffectRenderOp::LensDistortion { grade },
                1,
                true,
                |dci| {
                    assert_eq!(dci.spatial_passes, 1);
                    assert_eq!(dci.scratch_bytes, grade.gpu_upload_bytes(4096, 2160));
                },
            );
        }
    }
}
