//! Bounded angular maps shared with the direct spatial shader. Express
//! angles in half turns to avoid a second reduction at the longitude seam.
use std::f32::consts::{FRAC_1_PI, PI};

/// Sine and cosine of πx. Nearest quadrant reduces to [-π/4, π/4].
pub(crate) fn sin_cos(x: f32) -> [f32; 2] {
    let q = (x * 2. + 0.5).floor();
    let a = (x - q * 0.5) * PI;
    let t = a * a;
    let s = ((((-2.5052108e-8 * t + 2.7557319e-6) * t - 0.0001984127) * t + 0.008333334) * t
        - 0.16666667)
        * t;
    let c =
        ((((-2.755_732e-7 * t + 2.4801588e-5) * t - 0.0013888889) * t + 0.041666668) * t - 0.5) * t;
    let (s, c) = (a + a * s, 1. + c);
    match (q as i32) & 3 {
        0 => [s, c],
        1 => [c, -s],
        2 => [-s, -c],
        _ => [-c, s],
    }
}

/// atan2(y,x)/π. The 45° addition formula gives a converging alternating
/// series on |t| ≤ tan(π/8). Both zero is the deterministic pole meridian.
pub(crate) fn angle(y: f32, x: f32) -> f32 {
    let (u, v) = (x.abs(), y.abs());
    let largest = u.max(v);
    if largest == 0. {
        return 0.;
    }
    let ratio = u.min(v) / largest;
    let (base, t) = if ratio > 0.41421357 {
        (0.25, (ratio - 1.) / (ratio + 1.))
    } else {
        (0., ratio)
    };
    let a = t * t;
    let p = (((((((1. / 17. * a - 1. / 15.) * a + 1. / 13.) * a - 1. / 11.) * a + 1. / 9.) * a
        - 1. / 7.)
        * a
        + 1. / 5.)
        * a
        - 1. / 3.)
        * a;
    let z = base + (t + t * p) * FRAC_1_PI;
    let z = if v > u { 0.5 - z } else { z };
    let z = if x < 0. { 1. - z } else { z };
    if y < 0. {
        -z
    } else {
        z
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn angular_maps_match_the_reference_on_the_whole_sphere() {
        for i in -65536..65536 {
            let f = (i as f32 + 0.25) / 65536.;
            let [s, c] = sin_cos(f);
            let (a, b) = (f64::from(f) * std::f64::consts::PI).sin_cos();
            assert!((s - a as f32).abs() <= 2e-7 && (c - b as f32).abs() <= 2e-7);
            assert!((angle(s, c) - f).abs() <= 1.2e-7);
        }
        assert_eq!(angle(0., 0.), 0.);
    }
}
