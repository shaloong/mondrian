use super::*;
use mondrian_effects::{EffectRenderOp, WavePin, WaveQuality, WaveType, WaveWarpGrade};

#[test]
fn spatial_chain_wave_warp_runs_all_shapes_in_one_draw() {
    let context = pollster::block_on(crate::GpuContext::new_without_float32_filterable_for_test())
        .expect("GPU required for wave warp");
    for (i, kind) in WaveType::ALL.into_iter().enumerate() {
        let grade = WaveWarpGrade::new(
            kind,
            if i % 2 == 0 { 10. } else { -13.5 },
            if i == 1 { 1. } else { 40. },
            [90., 270., 43.7, 0., 180., 134.5, -24., 90., 31.][i],
            match kind {
                WaveType::Square => 0.,
                WaveType::Noise => -19.75,
                WaveType::SmoothNoise => 32_768.25,
                _ => 0.25,
            },
            WavePin::ALL[i],
            WaveQuality::ALL[i % 3],
        )
        .unwrap();
        super::spatial_parity::compare(
            &context,
            EffectFrameExtent::new(137, 79),
            EffectRenderOp::WaveWarp { grade },
            1,
            true,
            |dci| {
                assert_eq!(dci.spatial_passes, 1);
                assert_eq!(dci.scratch_bytes, grade.gpu_upload_bytes(4096, 2160));
            },
        );
    }
}
