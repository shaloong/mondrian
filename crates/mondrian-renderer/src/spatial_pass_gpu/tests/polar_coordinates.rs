use super::*;
use mondrian_effects::{PolarConversion, PolarCoordinatesGrade, PolarInterpolation};

#[test]
fn gpu_polar_coordinates_checks_wrap_coverage_and_nearest_ties() {
    let parity = super::remap_parity::RemapParity::new();
    for conversion in [PolarConversion::RectToPolar, PolarConversion::PolarToRect] {
        for interpolation in [PolarInterpolation::Nearest, PolarInterpolation::Bilinear] {
            let grade = PolarCoordinatesGrade::new(conversion, interpolation);
            let pass = EffectGpuSpatialPass::PolarCoordinates { grade };
            for (w, h) in [
                (1, 1),
                (6, 4),
                (9, 8),
                (16, 7),
                (173, 113),
                (8192, 17),
                (19, 8192),
                (1, 8192),
                (8192, 1),
            ] {
                parity.compare(&pass, w, h, |pixels, w, h| {
                    mondrian_effects::polar_coordinates_frame_f32(pixels, w, h, grade)
                });
            }
        }
    }
}
