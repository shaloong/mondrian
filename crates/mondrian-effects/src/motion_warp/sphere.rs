//! Inverse equirectangular projection. Keep the same elementary operations
//! and quadrant reductions as motion_sphere.wgsl, including at the seam.
#[cfg(test)]
mod tests;
use super::{Map, MotionWarpError, MotionWarpGrade};
use glam::{DMat3, Vec2};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

/// Angular extent of a stabilized monoscopic panorama.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SphericalCrop {
    /// Preserve all longitudes and trim the latitude by the pole excursion.
    Automatic,
    /// Render the complete sphere, including the poles.
    None,
    /// Retain a fixed central 90% on both axes.
    Fixed,
}

impl MotionWarpGrade {
    /// The row-major rotation maps output rays to encoded source rays.
    pub fn sphere(rotation: [[f64; 3]; 3], crop: SphericalCrop) -> Result<Self, MotionWarpError> {
        let m = DMat3::from_cols_array_2d(&rotation);
        if !m.is_finite() {
            return Err(MotionWarpError::Coordinates);
        }
        if m.determinant() <= 0. || !(m.transpose() * m).abs_diff_eq(DMat3::IDENTITY, 1e-6) {
            return Err(MotionWarpError::Degenerate);
        }
        let span = match crop {
            SphericalCrop::Automatic => {
                let angle = rotation[1][0].hypot(rotation[1][2]).atan2(rotation[1][1].abs());
                [
                    1.,
                    (1. - angle / std::f64::consts::FRAC_PI_2).max(0.75) as f32,
                ]
            }
            SphericalCrop::None => [1., 1.],
            SphericalCrop::Fixed => [0.9, 0.9],
        };
        let matrix = rotation.map(|row| row.map(|v| v as f32));
        Ok(Self {
            map: Map::Sphere { matrix, span },
            identity: span == [1., 1.] && m.abs_diff_eq(DMat3::IDENTITY, 1e-12),
            source: None,
        })
    }
}

// Quarter turns avoid a large subtraction near the poles. Both series
// are evaluated only in [-pi/4, pi/4].
fn ray(angle: f32) -> Vec2 {
    let quadrant = (angle + 0.5).floor();
    let x = (angle - quadrant) * FRAC_PI_2;
    let z = x * x;
    let s = x
        * (1.
            + z * (-1. / 6.
                + z * (1. / 120. + z * (-1. / 5040. + z * (1. / 362880. - z / 39916800.)))));
    let c =
        1. + z * (-1. / 2. + z * (1. / 24. + z * (-1. / 720. + z * (1. / 40320. - z / 3628800.))));
    match (quadrant as i32) & 3 {
        0 => Vec2::new(s, c),
        1 => Vec2::new(c, -s),
        2 => Vec2::new(-s, -c),
        _ => Vec2::new(-c, s),
    }
}

fn phase(y: f32, x: f32) -> f32 {
    let (u, v) = (x.abs(), y.abs());
    let big = u.max(v);
    if big == 0. {
        return 0.;
    }
    let small = u.min(v);
    // Reduce by pi/4 on the second half of the octant.
    let shift = small > 0.41421357 * big;
    let t = if shift {
        (small - big) / (small + big)
    } else {
        small / big
    };
    let z = t * t;
    let mut series = 1. / 19.;
    for k in (1..=8).rev() {
        series = 1. / ((2 * k + 1) as f32) - z * series;
    }
    let mut a = t * (1. - z * series);
    if shift {
        a += FRAC_PI_4;
    }
    if v > u {
        a = FRAC_PI_2 - a;
    }
    if x < 0. {
        a = PI - a;
    }
    if y < 0. {
        -a
    } else {
        a
    }
}

pub(super) fn position(uv: Vec2, size: Vec2, controls: [[f32; 4]; 3]) -> Vec2 {
    let [[_, w, h, a], [b, c, d, e], [f, g, i, j]] = controls;
    let lon = ray((uv.x - 0.5) * (4. * w));
    let lat = ray((0.5 - uv.y) * (2. * h));
    let dot = |a, b, c| a * (lat.y * lon.x) + b * lat.x + c * (lat.y * lon.y);
    let x: f32 = dot(a, b, c);
    let y = dot(d, e, f);
    let z = dot(g, i, j);
    let u = 0.5 + phase(x, z) / TAU;
    let v = 0.5 - phase(y, (x * x + z * z).sqrt()) / PI;
    Vec2::new(u - u.floor(), v.clamp(0., 1.)) * size - Vec2::splat(0.5)
}
