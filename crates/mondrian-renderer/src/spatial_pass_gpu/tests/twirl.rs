use super::*;

#[test]
fn gpu_twirl_preserves_hidden_colours_and_resolves_the_full_angle_at_eight_k() {
    let parity = super::remap_parity::RemapParity::new();
    for (width, height, angle, radius, centre) in [
        (1, 1, 360000., 100., [0., 0.]),
        (13, 17, 90., 0., [6., 2.]),
        (13, 17, 0., 80., [6., 2.]),
        (31, 9, 30., 7., [6.05, 2.125]),
        (13, 13, 180., 50., [6., 6.]),
        (31, 17, 360000., 100., [f32::MAX, -f32::MAX]),
        (5, 8192, -360000., 100., [2.125, 5000.125]),
        (8192, 5, 345678.75, 80., [4095.75, 2.5]),
        (8192, 1, -275., 100., [2500.5, 0.]),
        (401, 169, 360000., 74.125, [199.5, 77.375]),
        (113, 71, -180., 97., [-11.25, -21.625]),
        (503, 421, -359999.75, 100., [295.5, 210.125]),
    ] {
        let grade = mondrian_effects::TwirlGrade::new(angle, radius, centre).unwrap();
        let pass = EffectGpuSpatialPass::Twirl { grade };
        parity.compare(&pass, width, height, |pixels, w, h| {
            mondrian_effects::twirl_frame_f32(pixels, w, h, grade)
        });
    }
}
