use super::*;
use mondrian_effects::{LensFlareGrade, LensFlareType};

#[test]
fn gpu_lens_flare_tracks_straight_colour_at_low_coverage() {
    let parity = super::remap_parity::RemapParity::new();
    for lens in [
        LensFlareType::Zoom50To300,
        LensFlareType::Prime35,
        LensFlareType::Prime105,
    ] {
        for (w, h, centre) in [
            (1, 1, [0.5, 0.5]),
            (13, 8, [6.5, 2.25]),
            (97, 67, [36.125, 27.625]),
            (123, 131, [-15.125, 80.75]),
            (8192, 17, [4102.5, 3.5]),
            (13, 8192, [3.125, 5100.5]),
            (117, 79, [f32::MAX, -f32::MAX]),
        ] {
            let grade = LensFlareGrade::new(300., 0.125, centre, lens).unwrap();
            let pass = EffectGpuSpatialPass::LensFlare { grade };
            parity.compare(&pass, w, h, |pixels, w, h| {
                mondrian_effects::lens_flare_frame_f32(pixels, w, h, grade)
            });
        }
    }
}
