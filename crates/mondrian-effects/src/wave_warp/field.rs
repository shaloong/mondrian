//! Host projection for the CPU sampler and the storage pass in wave_warp.wgsl.
//! One signed cell, 48 fractional bits and a Q30 pin term per sub-column/row.
//! Addition happens before reduction so discontinuities and negative noise
//! cells do not depend on the shader's trigonometric implementation.

use super::{
    smoothstep01, WavePin, WaveType, WaveWarpGrade, WAVE_WARP_CENTRE_PIN_FRACTION,
    WAVE_WARP_PIN_MARGIN,
};
use std::sync::OnceLock;

const TURN: u64 = 1 << 48;

/// Exact renderer phase, including the wrapping lattice index for noise.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub(super) struct Phase {
    cells: u32,
    sub: u64,
}

impl Phase {
    pub fn new(kind: WaveType, turns: f64) -> Self {
        let scaled = (turns.fract() * TURN as f64).round() as i64;
        let cells = if matches!(kind, WaveType::Noise | WaveType::SmoothNoise) {
            let whole = turns.trunc().rem_euclid(4294967296.) as u32;
            whole.wrapping_add((scaled >> 48) as u32)
        } else {
            0
        };
        Self { cells, sub: scaled as u64 & (TURN - 1) }
    }

    pub const fn fraction(self) -> f32 {
        self.sub as f32 / TURN as f32
    }
}
const UNIT: i32 = 1 << 30;
const STEPS: usize = 32768;
const ARC_BANDS: usize = 12;
const HEADER: usize = 8;

fn fixed(x: f64) -> i32 {
    (x * f64::from(UNIT)).round() as i32
}

fn interpolate(table: &[i32], index: usize, fraction: u32) -> i32 {
    let a = table[index];
    let b = table[index + 1];
    a + (((b - a) as i64 * i64::from(fraction)) >> 32) as i32
}

fn sine() -> &'static [i32] {
    static CURVE: OnceLock<Vec<i32>> = OnceLock::new();
    CURVE.get_or_init(|| {
        (0..=STEPS)
            .map(|i| fixed((i as f64 * std::f64::consts::FRAC_PI_2 / STEPS as f64).sin()))
            .collect()
    })
}

// The arc has an infinite slope at a wrap. Refine towards the tip:
// each band spans 1/16 the domain of its predecessor and uses half
// as many segments. The interpolation error stays nearly constant.
fn arc() -> &'static [i32] {
    static CURVE: OnceLock<Vec<i32>> = OnceLock::new();
    CURVE.get_or_init(|| {
        let mut values = Vec::with_capacity(arc_len());
        for band in 0..ARC_BANDS {
            let n = STEPS >> band;
            for i in 0..=n {
                let d = i as f64 / ((n as u64) << (4 * band)) as f64;
                values.push(fixed((d * (2. - d)).sqrt()));
            }
        }
        values
    })
}

const fn arc_len() -> usize {
    2 * STEPS - ((2 * STEPS) >> ARC_BANDS) + ARC_BANDS
}

fn centre() -> &'static [i32] {
    static CURVE: OnceLock<Vec<i32>> = OnceLock::new();
    CURVE.get_or_init(|| {
        (0..=STEPS)
            .map(|i| fixed(smoothstep01((i as f64 / STEPS as f64).sqrt())))
            .collect()
    })
}

fn noise(cell: u32) -> i32 {
    let bits = (cell.wrapping_mul(2_654_435_761).rotate_left(13) ^ 0x9e37_79b9) >> 8;
    // Expand 24 bits to 31, including both endpoints.
    ((bits << 7) | (bits >> 17)) as i32 - UNIT
}

fn mul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 30) as i32
}

#[derive(Clone, Copy, Default)]
pub(super) struct Axis {
    phase: u64,
    cell: u32,
    pin: i32,
}

pub(super) struct Field {
    grade: WaveWarpGrade,
    extent: [usize; 2],
    axis: [f64; 2],
    gain: [i32; 2],
    shift: u32,
    curve: &'static [i32],
    centre: &'static [i32],
    pub samples: usize,
}

impl Field {
    pub fn new(grade: WaveWarpGrade, width: usize, height: usize) -> Self {
        let (x, y) = grade.axis();
        let axis = [x, y];
        // Scale small crests up to preserve subpixel motion. Keep the final
        // shift below 32 so the shader can combine two product limbs.
        let extra = (grade.wave_height.abs() as u32).leading_zeros().saturating_sub(17).min(9);
        Self {
            grade,
            extent: [width, height],
            axis,
            gain: axis.map(|v| {
                (v * f64::from(grade.wave_height) * f64::from(65536 << extra)).round() as i32
            }),
            shift: 22 + extra,
            curve: match grade.wave_type {
                WaveType::Sine => sine(),
                WaveType::Circle | WaveType::NonCircle | WaveType::Semicircle => arc(),
                _ => &[],
            },
            centre: if grade.pin == WavePin::Center {
                centre()
            } else {
                &[]
            },
            samples: grade.quality.samples_per_axis() as usize,
        }
    }

    pub fn axis_sample(&self, dim: usize, i: usize) -> Axis {
        let pos = (i as f64 + 0.5) / self.samples as f64;
        let size = self.extent[dim] as f64;
        let u = (pos - 0.5) * self.axis[dim] / f64::from(self.grade.wave_width);
        // Round signed terms symmetrically. Opposite projections of the
        // same diagonal must cancel exactly even at half a phase quantum.
        let mut cell = u.trunc() as i64 as u32;
        let mut phase = (u.fract() * TURN as f64).round() as i64;
        if dim == 0 {
            cell = cell.wrapping_sub(self.grade.phase.cells);
            phase -= self.grade.phase.sub as i64;
        }
        let edge = match (self.grade.pin, dim) {
            (WavePin::AllEdges, _)
            | (WavePin::HorizontalEdges, 1)
            | (WavePin::VerticalEdges, 0) => pos.min(size - pos),
            (WavePin::LeftEdge, 0) | (WavePin::TopEdge, 1) => pos,
            (WavePin::RightEdge, 0) | (WavePin::BottomEdge, 1) => size - pos,
            _ => size,
        };
        let pin = if self.grade.pin == WavePin::Center {
            let r = WAVE_WARP_CENTRE_PIN_FRACTION * self.extent[0].min(self.extent[1]) as f64;
            fixed(((pos - size * 0.5) / r).powi(2).min(1.))
        } else {
            fixed(smoothstep01(edge / (size * WAVE_WARP_PIN_MARGIN)))
        };
        Axis {
            phase: phase as u64 & (TURN - 1),
            cell: cell.wrapping_add((phase >> 48) as u32),
            pin,
        }
    }

    fn wave(&self, x: Axis, y: Axis) -> i32 {
        let sum = x.phase + y.phase;
        let t = sum & (TURN - 1);
        let d = t.min(TURN - t);
        match self.grade.wave_type {
            WaveType::Sine => {
                let p = d.min(TURN / 2 - d);
                if p == TURN / 4 {
                    return if t < TURN / 2 { UNIT } else { -UNIT };
                }
                let value = interpolate(self.curve, (p >> 31) as usize, (p << 1) as u32);
                if t < TURN / 2 {
                    value
                } else {
                    -value
                }
            }
            WaveType::Square => {
                if t < TURN / 2 {
                    UNIT
                } else {
                    -UNIT
                }
            }
            WaveType::Triangle => ((d >> 16) as i32).wrapping_sub(UNIT),
            WaveType::Sawtooth => (t >> 17) as i32 - UNIT,
            kind @ (WaveType::Circle | WaveType::NonCircle | WaveType::Semicircle) => {
                let h = if d == 0 {
                    0
                } else if d == TURN / 2 {
                    UNIT
                } else {
                    let band = ((d.leading_zeros() - 17) / 4) as usize;
                    let start = 2 * (STEPS - (STEPS >> band)) + band;
                    let u = d << (3 * band);
                    interpolate(self.curve, start + (u >> 32) as usize, u as u32)
                };
                if kind == WaveType::Semicircle {
                    h
                } else if kind == WaveType::Circle {
                    h - (UNIT - h)
                } else {
                    (UNIT - h) - h
                }
            }
            WaveType::Noise | WaveType::SmoothNoise => {
                let cell = x.cell.wrapping_add(y.cell).wrapping_add((sum >> 48) as u32);
                let a = noise(cell);
                if self.grade.wave_type == WaveType::Noise {
                    return a;
                }
                let b = noise(cell.wrapping_add(1));
                let s = (t >> 18) as i32;
                let weight = mul(s, s) + 2 * mul(mul(s, s), UNIT - s);
                a + mul(b - a, weight)
            }
        }
    }

    pub fn offset(&self, x: Axis, y: Axis) -> [i64; 2] {
        let pin = if self.centre.is_empty() {
            x.pin.min(y.pin)
        } else {
            let t = x.pin as u32 + y.pin as u32;
            if t >= UNIT as u32 {
                UNIT
            } else {
                interpolate(self.centre, (t >> 15) as usize, t << 17)
            }
        };
        let weight = mul(self.wave(x, y), pin);
        self.gain.map(|gain| (i64::from(gain) * i64::from(weight)) >> self.shift)
    }
}

impl WaveWarpGrade {
    /// Per-call CPU column projections. The full private frame is charged
    /// separately, and the immutable response tables are process-wide.
    pub(crate) fn column_bytes(&self, width: u32) -> usize {
        if self.is_identity() {
            return 0;
        }
        (width as usize)
            .saturating_mul(self.quality.samples_per_axis() as usize)
            .saturating_mul(std::mem::size_of::<Axis>())
    }

    /// Exact byte count for the projected axes and the selected response tables.
    pub fn gpu_upload_bytes(&self, width: u32, height: u32) -> u64 {
        let knots = match self.wave_type {
            WaveType::Sine => STEPS + 1,
            WaveType::Circle | WaveType::NonCircle | WaveType::Semicircle => arc_len(),
            _ => 0,
        } + if self.pin == WavePin::Center {
            STEPS + 1
        } else {
            0
        };
        4 * (HEADER + knots) as u64
            + 16 * (u64::from(width) + u64::from(height))
                * u64::from(self.quality.samples_per_axis())
    }

    /// The shader reads each axis as a fractional word pair, cell and pin.
    pub fn gpu_words(&self, width: u32, height: u32) -> Option<Vec<u32>> {
        let bytes = self.gpu_upload_bytes(width, height);
        if width == 0 || height == 0 || bytes > u64::from(u32::MAX) {
            return None;
        }
        let field = Field::new(*self, width as usize, height as usize);
        let mut words = Vec::new();
        words.try_reserve_exact((bytes / 4) as usize).ok()?;
        words.extend([
            self.wave_type.as_u32(),
            field.samples as u32,
            field.gain[0] as u32,
            field.gain[1] as u32,
            field.curve.len() as u32,
            (field.curve.len() + field.centre.len()) as u32,
            u32::from(!field.centre.is_empty()),
            if self.is_identity() { 0 } else { field.shift },
        ]);
        words.extend(field.curve.iter().chain(field.centre).map(|&v| v as u32));
        for dim in 0..2 {
            for i in 0..field.extent[dim] * field.samples {
                let a = field.axis_sample(dim, i);
                words.extend([a.phase as u32, (a.phase >> 32) as u32, a.cell, a.pin as u32]);
            }
        }
        (words.len() * 4 == bytes as usize).then_some(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave_warp::{wave_value, WaveQuality};

    #[test]
    fn diagonal_cells_cancel_exactly_at_integral_and_half_turns() {
        for angle in [45., 225., -315.] {
            for (phase, expected) in [(0., UNIT), (0.5, -UNIT)] {
                let grade = WaveWarpGrade::new(
                    WaveType::Square,
                    10.,
                    1.,
                    angle,
                    phase,
                    WavePin::None,
                    WaveQuality::High,
                )
                .unwrap();
                let field = Field::new(grade, 8192, 8192);
                for i in 0..32768 {
                    assert_eq!(
                        field.wave(field.axis_sample(0, i), field.axis_sample(1, i)),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn projected_wave_matches_double_precision_across_cells_and_arc_tips() {
        for kind in WaveType::ALL {
            let grade = WaveWarpGrade::new(kind, 10., 1., 90., 0., WavePin::None, WaveQuality::Low)
                .unwrap();
            let field = Field::new(grade, 1, 1);
            let mut seed = 13u64;
            for i in 0..10000 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let phase = match i {
                    0..=47 => 1u64 << i,
                    48..=95 => TURN - (1u64 << (i - 48)),
                    96 => 0,
                    _ => seed & (TURN - 1),
                };
                let cell = -3;
                let x = Axis { phase, cell: cell as u32, pin: UNIT };
                let actual = f64::from(field.wave(x, Axis::default())) / f64::from(UNIT);
                let expected = wave_value(kind, cell as f64 + phase as f64 / TURN as f64);
                assert!(
                    (actual - expected).abs() < 2e-8,
                    "{kind:?} {phase} {actual} {expected}"
                );
            }
        }
    }

    #[test]
    fn wave_axes_hold_periods_across_rows_and_charge_the_exact_upload() {
        for direction in [90., 450., -270.] {
            for quality in WaveQuality::ALL {
                let grade = WaveWarpGrade::new(
                    WaveType::Square,
                    10.,
                    1.,
                    direction,
                    0.,
                    WavePin::None,
                    quality,
                )
                .unwrap();
                let field = Field::new(grade, 8192, 8192);
                let a = field.axis_sample(0, 8191 * field.samples);
                assert_eq!(
                    field.wave(a, field.axis_sample(1, 0)),
                    field.wave(a, field.axis_sample(1, 8191))
                );
                let words = grade.gpu_words(8192, 1).unwrap();
                assert_eq!(words.len() as u64 * 4, grade.gpu_upload_bytes(8192, 1));
                assert!(grade.gpu_words(u32::MAX, 1).is_none());
            }
        }
    }
}
