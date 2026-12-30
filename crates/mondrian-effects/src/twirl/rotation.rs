//! Resolve the angular phase with integer arithmetic on both devices.
//! A binary32 angle can lose several pixels of phase at a thousand turns.
//! See twirl.wgsl for the same operations split into 32-bit limbs.
use super::TwirlGrade;
use crate::radial_remap::Projection;
use std::sync::LazyLock;

const QUARTER: u32 = 1 << 30;
const SEGMENTS: usize = 1 << 14;
const PIXEL: f64 = 65536.;
const RADIAL_SCALE: f64 = (1_u64 << 48) as f64;

// One quadrant. Linear interpolation bounds the error by step² / 8.
static SINE: LazyLock<Vec<u32>> = LazyLock::new(|| {
    (0..=SEGMENTS)
        .map(|i| {
            let angle = std::f64::consts::FRAC_PI_2 * i as f64 / SEGMENTS as f64;
            (angle.sin() * f64::from(QUARTER)).round() as u32
        })
        .collect()
});

fn sine(phase: u32) -> i32 {
    let mirror = if phase & QUARTER == 0 {
        phase
    } else {
        phase.wrapping_neg()
    };
    let t = mirror & (QUARTER * 2 - 1);
    let index = (t >> 16) as usize;
    let table = &*SINE;
    let a = table[index];
    let b = table[(index + 1).min(SEGMENTS)];
    let k = (u64::from(b - a) * u64::from(t & 65535) + 32768) >> 16;
    let value = (a + k as u32) as i32;
    if (phase as i32) < 0 {
        -value
    } else {
        value
    }
}

#[derive(Clone, Copy)]
pub(super) struct Axis {
    direct: i64,
    cross: i64,
    radial: u64,
}

pub(super) struct Rotation {
    projection: Projection,
    direction: f64,
    scale: f64,
}

impl Rotation {
    pub(super) fn new(grade: TwirlGrade, projection: Projection) -> Self {
        let turns = f64::from(grade.angle_degrees) / 360.;
        Self {
            projection,
            direction: turns.signum(),
            scale: turns.abs().sqrt() * RADIAL_SCALE,
        }
    }

    pub(super) fn axis(&self, axis: usize, i: usize) -> Axis {
        let radius = self.projection.radii[axis];
        let delta = i as f64 - self.projection.centre[axis];
        let v = if delta.abs() >= radius {
            1.
        } else {
            delta / radius
        };
        // The inverse is computed in the authored circle. The orthogonal
        // term must be scaled by the other axis on a nonuniform preview.
        let direct = (v * radius * PIXEL).round() as i64;
        let cross = (v * self.projection.radii[1 - axis] * PIXEL * self.direction).round() as i64;
        let fraction = if axis == 0 { v * v } else { 1. - v * v };
        Axis {
            direct,
            cross,
            radial: (fraction * self.scale).round() as u64,
        }
    }
}

#[inline]
fn scale(distance: i64, gain: i32) -> i64 {
    let product = i128::from(distance) * i128::from(gain);
    ((product + (1 << 29) - i128::from(product < 0)) >> 30) as i64
}

#[inline]
pub(super) fn displacement(x: Axis, y: Axis) -> Option<[f64; 2]> {
    // v = sqrt(abs(turns)) * (1 - x² - y²), in Q48. Squaring leaves
    // 96 fractional bits. Keep the nearest Q32 turn, discarding whole turns.
    let v = u128::from(y.radial.checked_sub(x.radial)?);
    let phase = ((v * v + (1 << 63)) >> 64) as u32;
    if phase == 0 {
        return None;
    }
    let sin = sine(phase);
    let cos_minus_one = sine(phase.wrapping_add(QUARTER)) - QUARTER as i32;
    let dx = scale(x.direct, cos_minus_one) + scale(y.cross, sin);
    let dy = scale(y.direct, cos_minus_one) - scale(x.cross, sin);
    if dx == 0 && dy == 0 {
        return None;
    }
    Some([dx as f64 / PIXEL, dy as f64 / PIXEL])
}

impl TwirlGrade {
    pub(crate) fn projection(self, width: usize, height: usize) -> Projection {
        let side = match self.reference_grid {
            Some([w, h]) => f64::from(w.min(h)),
            None => width.min(height) as f64,
        };
        let radius = if self.is_identity() {
            0.
        } else {
            side * f64::from(self.radius_percent) / 100.
        };
        Projection::new(self.centre, radius, self.reference_grid, [width, height])
    }

    /// Two Q16 displacements and a 64-bit radial term per axis sample,
    /// followed by the immutable quarter-wave table.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        16 * (width as u64 + height as u64) + 4 * (SEGMENTS as u64 + 1)
    }

    /// Axis coefficients and rotation table for a single raster.
    pub fn gpu_words(self, width: u32, height: u32) -> Vec<u32> {
        let rotation = Rotation::new(self, self.projection(width as usize, height as usize));
        let mut words = Vec::with_capacity(Self::gpu_upload_bytes(width, height) as usize / 4);
        for (axis, length) in [width, height].into_iter().enumerate() {
            for i in 0..length {
                let a = rotation.axis(axis, i as usize);
                words.extend([
                    a.direct as u32,
                    a.cross as u32,
                    a.radial as u32,
                    (a.radial >> 32) as u32,
                ]);
            }
        }
        words.extend_from_slice(&SINE);
        words
    }
}
