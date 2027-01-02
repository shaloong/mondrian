use super::*;

#[test]
fn gpu_mirror_preserves_hidden_colour_and_resolves_extreme_centres_at_eight_k() {
    let parity = super::remap_parity::RemapParity::new();
    for (width, height, angle, centre) in [
        (1, 1, 0., [0., 0.]),
        (13, 17, 90., [6.5, 2.]),
        (13, 17, -90., [6.375, 2.]),
        (13, 17, 180., [6., 2.25]),
        (19, 19, -135., [4., 4.]),
        (13, 13, 359999.75, [5.125, 6.375]),
        (31, 17, 22.125, [1000000., -1000000.]),
        (31, 17, 45., [1000000., 1000000.]),
        (31, 17, 0., [0., -1000000.]),
        (31, 17, 0., [0., 1000000.]),
        (5, 8192, -360000., [2.125, 5000.125]),
        (8192, 5, 345678.75, [4095.75, 2.5]),
        (8192, 1, -275., [2500.5, 0.]),
        (1, 8192, 12.75, [0., 4039.375]),
        (503, 421, -359999.75, [295.5, 210.125]),
    ] {
        let grade = mondrian_effects::MirrorGrade::new(angle, centre).unwrap();
        let pass = EffectGpuSpatialPass::Mirror { grade };
        parity.compare(&pass, width, height, |pixels, w, h| {
            mondrian_effects::mirror_frame_f32(pixels, w, h, grade)
        });
    }
}
