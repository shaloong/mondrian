//! Inverse displacement for a spherical lens. Both backends address the
//! same radial lookup table. No per-pixel coordinate map is uploaded.
use super::SpherizeGrade;
use std::sync::LazyLock;

// Normalize r² to Q62. The two axis terms are capped at one, so their
// unsigned sum cannot overflow. Ignore at most eight double-precision ulps
// of residue at the exact rim (e.g. a 3-4-5 triangle).
const UNIT: u64 = 1 << 62;
const RIM: u64 = 8_192;
const LEVELS: usize = 62;
const SCALE: f64 = 4294967296.;

const fn bits(level: usize) -> u32 {
    11u32.saturating_sub(level as u32 / 4)
}

const fn table_words() -> usize {
    let mut words = LEVELS;
    let mut level = 0;
    while level < LEVELS {
        words += (1 << bits(level)) + 1;
        level += 1;
    }
    words
}

// v = 1 - d²/r². At the rim the fractional displacement behaves like
// sqrt(v), so halving the number of intervals every four octaves keeps
// the absolute interpolation error bounded. The table depends on no grade.
static PROFILE: LazyLock<Vec<u32>> = LazyLock::new(|| {
    let mut words = Vec::with_capacity(table_words());
    words.resize(LEVELS, 0);
    let mut lo = 0.5;
    for level in 0..LEVELS {
        words[level] = words.len() as u32;
        let n = 1 << bits(level);
        for i in 0..=n {
            let v: f64 = lo * (1. + f64::from(i) / f64::from(n));
            let projection = if v == 1. {
                1.
            } else {
                v.sqrt().acos() / (1. - v).sqrt()
            };
            let gain = 1. - std::f64::consts::FRAC_2_PI * projection;
            words.push((gain * SCALE).round() as u32);
        }
        lo *= 0.5;
    }
    words
});

#[derive(Clone, Copy)]
pub(super) struct Axis {
    delta: f32,
    squared: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Projection {
    pub centre: [f64; 2],
    pub radii: [f64; 2],
}

impl Projection {
    pub(super) fn span(&self, axis: usize, len: usize) -> std::ops::Range<usize> {
        let c = self.centre[axis];
        let r = self.radii[axis];
        // Include the bracketing pixels needed by bilinear interpolation.
        let first = (c - r).floor() as usize;
        let end = ((c + r).ceil() + 1.) as usize;
        first.min(len)..end.min(len)
    }

    pub(super) fn axis(&self, axis: usize, i: usize) -> Axis {
        let d = i as f64 - self.centre[axis];
        let r = self.radii[axis];
        if d.abs() >= r {
            return Axis { delta: 0., squared: UNIT };
        }
        let normalized = d / r;
        Axis {
            // Beyond this distance both sampling taps already clamp.
            delta: d.clamp(-1.0e9, 1.0e9) as f32,
            squared: (normalized * normalized * UNIT as f64).round() as u64,
        }
    }
}

/// Displacements are relative to integer pixel centres. Keeping them
/// separate avoids rounding away fractional steps on large grids.
#[inline]
pub(super) fn displacement(x: Axis, y: Axis) -> Option<[f32; 2]> {
    let q = x.squared + y.squared;
    if q == 0 || q >= UNIT - RIM {
        return None;
    }
    let v = UNIT - q;
    let shift = v.leading_zeros();
    let level = (shift - 2) as usize;
    let digits = bits(level);
    let normalized = ((v << shift) >> 32) as u32;
    let i = (normalized & 0x7fff_ffff) >> (31 - digits);
    let fraction = normalized << (digits + 1);
    let profile = &*PROFILE;
    let index = profile[level] as usize + i as usize;
    let a = profile[index];
    let b = profile[index + 1];
    let step = (u64::from(b - a) * u64::from(fraction)) >> 32;
    let gain = (a + step as u32) as f32 / SCALE as f32;
    Some([-x.delta * gain, -y.delta * gain])
}

impl SpherizeGrade {
    pub(crate) fn projection(self, width: usize, height: usize) -> Projection {
        let mut centre = self.centre.map(f64::from);
        let mut radii = [if self.is_identity() {
            0.
        } else {
            f64::from(self.radius_pixels)
        }; 2];
        if let Some(grid) = self.reference_grid {
            for axis in 0..2 {
                let scale = [width, height][axis] as f64 / f64::from(grid[axis]);
                centre[axis] = (centre[axis] + 0.5) * scale - 0.5;
                radii[axis] *= scale;
            }
        }
        Projection { centre, radii }
    }

    /// One scalar displacement profile and three words per axis coordinate.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        4 * (table_words() as u64 + 3 * (width as u64 + height as u64))
    }

    /// Distance terms and profile for the current sampling grid.
    pub fn gpu_words(self, width: u32, height: u32) -> Vec<u32> {
        let geometry = self.projection(width as usize, height as usize);
        let mut words = Vec::with_capacity(Self::gpu_upload_bytes(width, height) as usize / 4);
        for (axis, length) in [width, height].into_iter().enumerate() {
            for index in 0..length {
                let p = geometry.axis(axis, index as usize);
                words.extend([
                    p.delta.to_bits(),
                    p.squared as u32,
                    (p.squared >> 32) as u32,
                ]);
            }
        }
        words.extend_from_slice(&PROFILE);
        words
    }
}
