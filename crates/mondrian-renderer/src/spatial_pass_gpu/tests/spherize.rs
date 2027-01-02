use super::*;

#[test]
fn gpu_spherize_preserves_hidden_colours_and_resolves_the_full_radius_at_eight_k() {
    let parity = super::remap_parity::RemapParity::new();
    for (width, height, radius, centre) in [
        (1, 1, 2500., [0., 0.]),
        (19, 9, 0., [6., 2.]),
        (31, 9, 0.75, [6.05, 2.125]),
        (13, 13, 5., [6., 6.]),
        (31, 17, 2500., [f32::MAX, -f32::MAX]),
        (5, 8192, 2500., [2.125, 5000.125]),
        (8192, 5, 2500., [4095.75, 2.5]),
        (8192, 1, 2499.9998, [2500., 0.]),
        (401, 169, 203.875, [199.5, 77.375]),
        (113, 71, 149.125, [-91.25, -21.625]),
        (503, 421, 2500., [2510.5, 210.125]),
    ] {
        let grade = mondrian_effects::SpherizeGrade::new(radius, centre).unwrap();
        let pass = EffectGpuSpatialPass::Spherize { grade };
        parity.compare(&pass, width, height, |pixels, w, h| {
            mondrian_effects::spherize_frame_f32(pixels, w, h, grade)
        });
    }
}
