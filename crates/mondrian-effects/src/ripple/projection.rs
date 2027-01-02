//! Evaluate concentric waves without losing the fractional turn in binary32.
//! Coordinates are measured on the authored grid, sampling on the actual grid.
//! The corresponding integer operations on the device live in ripple.wgsl.

use super::{RippleGrade, RippleType, RIPPLE_MAX_CENTRE_PIXELS};
use crate::periodic::{sine, SEGMENTS, SINE};
use crate::radial_remap::Projection;
use std::sync::LazyLock;

const UNIT: u64 = 1 << 62;
const TURN: f64 = 4294967296.;
const BINS: usize = 3072;
const HEADER: usize = 8;

// For d² in [1/4,1), store the cubic expansion of d in Q44 and the
// quadratic expansion of 1/d in Q30. Other exponents are exact binary
// shifts. At interval width 1/4096, the Taylor remainders are bounded by
// 5/4096^4 and 40/4096^3 respectively, before coefficient rounding.
static PROFILE: LazyLock<Vec<[u32; 8]>> = LazyLock::new(|| {
    (1024..4096)
        .map(|i| {
            let d = (f64::from(i) / 4096.).sqrt();
            let u = 1. / (8192. * d * d);
            let root = d * (1u64 << 44) as f64;
            let reciprocal = (1u64 << 30) as f64 / d;
            let base = root.round() as u64;
            [
                base as u32,
                (base >> 32) as u32,
                (root * u).round() as u32,
                (0.5 * root * u * u).round() as u32,
                (0.5 * root * u * u * u).round() as u32,
                reciprocal.round() as u32,
                (reciprocal * u).round() as u32,
                (1.5 * reciprocal * u * u).round() as u32,
            ]
        })
        .collect()
});

#[inline]
fn radial_phase(square: u64, turns: u64) -> (u32, f32) {
    let exponent = (square.leading_zeros() - 2) / 2;
    let normalized = square << (2 * exponent);
    let index = (normalized >> 50) as usize - 1024;
    let t = (normalized >> 18) as u32;
    let [lo, hi, a, b, c, inv, slope, curve] = PROFILE[index];
    let mul = |v| ((u64::from(v) * u64::from(t)) >> 32) as u32;
    let root = ((u64::from(hi) << 32) | u64::from(lo)) + u64::from(mul(a - mul(b - mul(c))));
    let phase = ((u128::from(root) * u128::from(turns)) >> (44 + exponent)) as u32;
    let reciprocal = inv - mul(slope - mul(curve));
    (
        phase,
        reciprocal as f32 * f32::from_bits((97 + exponent) << 23),
    )
}

#[derive(Clone, Copy)]
pub(super) struct Axis {
    square: u64,
    amplitude: f32,
    nearest: bool,
}

pub(super) struct Wave {
    projection: Projection,
    heights: [f64; 2],
    turns: u64,
    phase: u32,
    asymmetric: bool,
    nearest: [usize; 2],
    exact: [f32; 2],
}

impl Wave {
    pub(super) fn new(grade: RippleGrade, width: usize, height: usize) -> Self {
        let size = [width, height];
        let grid = grade.reference_grid.map_or(size, |g| g.map(|n| n as usize));
        let radius = f64::from(grade.radius_pixels(grid[0], grid[1]));
        let projection = Projection::new(grade.centre, radius, grade.reference_grid, size);
        let mut wave = Self {
            projection,
            heights: [0.; 2],
            turns: (radius / f64::from(grade.wave_width) * TURN).round() as u64,
            phase: (f64::from(grade.phase).rem_euclid(1.) * TURN).round() as u64 as u32,
            asymmetric: grade.wave_type == RippleType::Asymmetric,
            nearest: projection.centre.map(|v| v.round() as usize),
            exact: [0.; 2],
        };
        if grade.is_identity() || radius == 0. || size.contains(&0) {
            wave.projection.radii = [0.; 2];
            return wave;
        }
        // The nearest pixel is the only one that can be arbitrarily close
        // to the centre. Resolve its direction once before quantising d².
        let scale = [0, 1].map(|a| size[a] as f64 / grid[a] as f64);
        wave.heights = scale.map(|s| s * f64::from(grade.wave_height));
        let delta = [0, 1].map(|a| wave.nearest[a] as f64 - projection.centre[a]);
        let d = (delta[0] / scale[0]).hypot(delta[1] / scale[1]);
        if d > 0. && d < radius {
            let offset = grade.radial_displacement(d, radius) / d;
            wave.exact = delta.map(|v| (v * offset) as f32);
        }
        wave
    }

    pub(super) fn footprint(&self) -> Projection {
        // The inverse can leave the wave circle by up to the crest height.
        Projection {
            centre: self.projection.centre,
            radii: [0, 1].map(|a| self.projection.radii[a] + self.heights[a]),
        }
    }

    pub(super) fn axis(&self, a: usize, i: usize) -> Axis {
        let delta = i as f64 - self.projection.centre[a];
        let radius = self.projection.radii[a];
        let v = if delta.abs() >= radius {
            1.
        } else {
            delta / radius
        };
        Axis {
            square: (v * v * UNIT as f64).round() as u64,
            amplitude: (v * self.heights[a]) as f32,
            nearest: i == self.nearest[a],
        }
    }

    #[inline]
    pub(super) fn displacement(&self, x: Axis, y: Axis) -> Option<[f64; 2]> {
        let square = x.square + y.square;
        let delta = if x.nearest && y.nearest {
            self.exact
        } else {
            if square == 0 || square >= UNIT {
                return None;
            }
            let (turn, reciprocal) = radial_phase(square, self.turns);
            let s = sine(turn.wrapping_sub(self.phase));
            let wave = if self.asymmetric {
                (s as u32).wrapping_add(1 << 30) as f32 / 2147483648.
            } else {
                s as f32 / 1073741824.
            };
            let rim = ((UNIT - square) >> 32) as f32 / 1073741824.;
            let gain = (rim * rim) * (wave * reciprocal);
            [x.amplitude * gain, y.amplitude * gain]
        };
        (delta != [0.; 2]).then(|| delta.map(f64::from))
    }
}

impl RippleGrade {
    /// Bind the authored pixel centre, wavelength, and wave height to a project grid.
    /// Returns `None` for an empty grid or an unrepresentable midpoint.
    pub fn with_reference_grid(mut self, grid: [u32; 2]) -> Option<Self> {
        crate::resample::reference_midpoint(grid, RIPPLE_MAX_CENTRE_PIXELS)?;
        self.reference_grid = Some(grid);
        Some(self)
    }

    pub(crate) fn reference_grid(self) -> Option<[u32; 2]> {
        self.reference_grid
    }

    pub(crate) fn snapshot_bytes(self, width: u32, height: u32) -> usize {
        Wave::new(self, width as usize, height as usize)
            .footprint()
            .snapshot_bytes(width, height)
    }

    /// Fixed header, three words per column and row, root and sine tables.
    pub const fn gpu_upload_bytes(width: u32, height: u32) -> u64 {
        4 * (HEADER + 8 * BINS + SEGMENTS + 1) as u64 + 12 * (width as u64 + height as u64)
    }

    /// Coefficients for the actual raster. No per-pixel map is materialised.
    pub fn gpu_words(self, width: u32, height: u32) -> Option<Vec<u32>> {
        let wave = Wave::new(self, width as usize, height as usize);
        let mut words = Vec::new();
        words
            .try_reserve_exact(usize::try_from(Self::gpu_upload_bytes(width, height) / 4).ok()?)
            .ok()?;
        words.extend([
            wave.turns as u32,
            (wave.turns >> 32) as u32,
            wave.phase,
            u32::from(wave.asymmetric),
            wave.nearest[0] as u32,
            wave.nearest[1] as u32,
            wave.exact[0].to_bits(),
            wave.exact[1].to_bits(),
        ]);
        for (a, length) in [width, height].into_iter().enumerate() {
            for i in 0..length {
                let axis = wave.axis(a, i as usize);
                words.extend([
                    axis.square as u32,
                    (axis.square >> 32) as u32,
                    axis.amplitude.to_bits(),
                ]);
            }
        }
        words.extend_from_slice(PROFILE.as_flattened());
        words.extend_from_slice(&SINE);
        Some(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ripple::apply_ripple_f32_controlled;

    #[test]
    fn ripple_extreme_parameters_match_analytic_reference_grid_displacements() {
        let mut peak = 0f64;
        for (w, h, grid, centre) in [
            (8192, 4320, [8192, 4320], [4095.99, 2159.5]),
            (281, 139, [3840, 2160], [1919.5, 1079.5]),
            (1024, 1024, [1024, 1024], [511.00003, 513.]),
            (299, 221, [3000, 1400], [-18.25, 594.125]),
        ] {
            for mode in RippleType::ALL {
                let grade = RippleGrade::new(100., centre, mode, 2., 400., 0.371)
                    .unwrap()
                    .with_reference_grid(grid)
                    .unwrap();
                let wave = Wave::new(grade, w, h);
                let scale = [w as f64 / grid[0] as f64, h as f64 / grid[1] as f64];
                for i in 0usize..10000 {
                    let [x, y] = if i == 0 {
                        wave.nearest
                    } else {
                        [(i * 5351) % w, (i * 311) % h]
                    };
                    let actual =
                        wave.displacement(wave.axis(0, x), wave.axis(1, y)).unwrap_or([0.; 2]);
                    let dx = (x as f64 + 0.5) / scale[0] - 0.5 - f64::from(centre[0]);
                    let dy = (y as f64 + 0.5) / scale[1] - 0.5 - f64::from(centre[1]);
                    let d = dx.hypot(dy);
                    let amount = if d == 0. {
                        0.
                    } else {
                        grade.radial_displacement(d, f64::from(grid[0].min(grid[1]))) / d
                    };
                    let expected = [dx * amount * scale[0], dy * amount * scale[1]];
                    for k in 0..2 {
                        let error = (actual[k] - expected[k]).abs() / scale[k];
                        peak = peak.max(error);
                        assert!(
                            error <= 0.00015,
                            "{centre:?} {x} {y} wanted {expected:?} got {actual:?}"
                        );
                    }
                }
            }
        }
        eprintln!("ripple peak displacement error in authored pixels {peak:e}");
    }

    #[test]
    fn ripple_uses_a_bounded_snapshot_and_preserves_the_unaffected_pixels() {
        let grade = RippleGrade::new(10., [50., 50.], RippleType::Symmetric, 2., 4., 0.25).unwrap();
        assert_eq!(grade.snapshot_bytes(100, 100), 29 * 29 * 16);
        let mut pixels = vec![[4., -3., 1., 0.]; 100 * 100];
        pixels[5050] = [2., 3., 4., 1e-12];
        let original = pixels.clone();
        let mut calls = 0;
        let status = apply_ripple_f32_controlled(&mut pixels, 100, 100, grade, &mut || {
            calls += 1;
            if calls == 3 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(status, Err("cancelled"));
        assert_eq!(pixels, original);
        assert!(crate::ripple::ripple_frame_f32(
            &mut pixels,
            100,
            100,
            grade
        ));
        assert_eq!(pixels[5050], original[5050]);
        assert_eq!(pixels[5051], [0.; 4]);
        assert_eq!(pixels[5060], original[5060]);
        assert_eq!(pixels[0], original[0]);
        let inactive =
            RippleGrade::new(0., [50., 50.], RippleType::Symmetric, 2., 4., 0.25).unwrap();
        assert_eq!(inactive.snapshot_bytes(100, 100), 0);
    }

    #[test]
    fn ripple_packet_fits_axis_budget_and_rejects_invalid_grids() {
        let grade =
            RippleGrade::new(100., [1., 1.], RippleType::Asymmetric, 2., 400., -0.25).unwrap();
        assert!(grade.with_reference_grid([0, 1080]).is_none());
        assert!(grade.with_reference_grid([1, u32::MAX]).is_none());
        assert_eq!(RippleGrade::gpu_upload_bytes(4096, 2160), 238_948);
        for (w, h) in [(1, 1), (4096, 2160), (8192, 3)] {
            let packet = grade.gpu_words(w, h).unwrap();
            assert_eq!(packet.len() as u64 * 4, RippleGrade::gpu_upload_bytes(w, h));
            assert_eq!(packet[2], 3 << 30);
            assert_eq!(packet[3], 1);
        }
    }
}
