//! Normalize a measured finite depth against distinct endpoints.
pub(crate) fn ratio(z: f32, b: f32, w: f32, clamp: bool) -> f32 {
    if z == b {
        return 0.;
    }
    if z == w {
        return 1.;
    }
    if clamp {
        if (z < b) == (w > b) {
            return 0.;
        }
        if (z > w) == (w > b) {
            return 1.;
        }
    }
    // Normalize extreme pairs independently. A common scale for all
    // three can silently flush a narrow, representable level range.
    let (n, ns) = difference(z, b);
    let (d, ds) = difference(w, b);
    let n = if d < 0. { -n } else { n };
    let d = d.abs();
    if ns == ds {
        return (n / d).clamp(f32::MIN, f32::MAX);
    }
    (f64::from(n) / f64::from(d) * 2_f64.powi(ns - ds))
        .clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
}

fn difference(a: f32, b: f32) -> (f32, i32) {
    let large = a.abs().max(b.abs()).to_bits();
    if large < 0x20000000 {
        let up = f32::from_bits(191 << 23);
        (a * up - b * up, -64)
    } else if large > 0x5f800000 {
        let down = f32::from_bits(63 << 23);
        (a * down - b * down, 64)
    } else {
        (a - b, 0)
    }
}
