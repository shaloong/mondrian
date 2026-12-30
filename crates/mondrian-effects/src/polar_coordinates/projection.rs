//! Deterministic coordinate arithmetic shared with polar_coordinates.wgsl.
//! Both directions return Q24 texel indices. Only the angular coordinate
//! of the polar input wraps. All other coordinates clamp at the boundary.
use super::{PolarConversion, PolarCoordinatesGrade};
use std::{f64::consts::TAU, sync::LazyLock};

pub(super) const UNIT: i64 = 1 << 24;
const RAY: f64 = (1u64 << 30) as f64;
const TURN: f64 = (1u64 << 32) as f64;
const OCTANT_STEPS: usize = 1 << 14;

// One octant parameterized by the ratio of the smaller absolute coordinate
// to the larger. The phase is in Q32 turns, the distance factor in Q30.
static OCTANT: LazyLock<Vec<[u32; 2]>> = LazyLock::new(|| {
    (0..=OCTANT_STEPS)
        .map(|i| {
            let ratio = i as f64 / OCTANT_STEPS as f64;
            [
                (ratio.atan() * (TURN / TAU)).round() as u32,
                (ratio.hypot(1.) * RAY).round() as u32,
            ]
        })
        .collect()
});

pub(super) fn ray(x: usize, width: usize) -> [i32; 2] {
    let (sin, cos) = (x as f64 * TAU / width as f64).sin_cos();
    [cos, sin].map(|v| (v * RAY).round() as i32)
}

#[inline]
pub(super) fn rectangular(size: [usize; 2], ray: [i32; 2], row: usize) -> [i64; 2] {
    std::array::from_fn(|i| size[i] as i64 * (UNIT / 2) + ((i64::from(ray[i]) * row as i64) >> 6))
}

#[inline]
pub(super) fn polar(size: [usize; 2], column: usize, row: usize) -> [i64; 2] {
    // In doubled coordinates the authored centre is integral for odd and
    // even rasters. Resolve the pole explicitly before dividing by the span.
    let dx = 2 * column as i64 - size[0] as i64;
    let dy = 2 * row as i64 - size[1] as i64;
    let [x, y] = [dx, dy].map(i64::unsigned_abs);
    let span = x.max(y);
    if span == 0 {
        return [0; 2];
    }
    let numerator = x.min(y) * OCTANT_STEPS as u64;
    let index = (numerator / span) as usize;
    let remainder = numerator % span;
    let table = &*OCTANT;
    let a = table[index];
    let b = table[(index + 1).min(OCTANT_STEPS)];
    let interpolate =
        |i: usize| a[i] + ((remainder * u64::from(b[i] - a[i]) + span / 2) / span) as u32;
    let mut phase = interpolate(0);
    if y > x {
        phase = (1 << 30) - phase;
    }
    if dx < 0 {
        phase = (1 << 31) - phase;
    }
    if dy < 0 {
        phase = phase.wrapping_neg();
    }
    let u = (u64::from(phase) * size[0] as u64) >> 8;

    // Near integer and half-integer radii the interpolation error must not
    // change nearest-neighbour ties or introduce a tiny extra coverage tap.
    let length = span * u64::from(interpolate(1));
    let nearest = (length + (1 << 29)) >> 30;
    let v = if nearest * nearest == x * x + y * y {
        nearest << 23
    } else {
        length >> 7
    };
    [u as i64, v as i64]
}

impl PolarCoordinatesGrade {
    /// One menu word followed by either one ray per column or an octant table.
    pub const fn gpu_upload_bytes(self, width: u32) -> u64 {
        let entries = match self.conversion {
            PolarConversion::RectToPolar => width as u64,
            PolarConversion::PolarToRect => (OCTANT_STEPS + 1) as u64,
        };
        4 + 8 * entries
    }

    /// Build the shader packet without uploading a dense coordinate map.
    pub fn gpu_words(self, width: u32) -> Vec<u32> {
        let mut words = Vec::with_capacity(self.gpu_upload_bytes(width) as usize / 4);
        words.push(
            u32::from(self.conversion.as_u8()) | (u32::from(self.interpolation.as_u8()) << 8),
        );
        match self.conversion {
            PolarConversion::RectToPolar => {
                for x in 0..width as usize {
                    words.extend(ray(x, width as usize).map(|v| v as u32));
                }
            }
            PolarConversion::PolarToRect => words.extend_from_slice(OCTANT.as_flattened()),
        }
        words
    }
}
