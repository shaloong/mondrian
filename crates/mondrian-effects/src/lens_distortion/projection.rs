//! Resolution-specific radial response shared with lens_distortion.wgsl.
//! Correction uses squared distance. Inversion needs resolution close to
//! the pole, so it uses the *remaining* squared radius on the front
//! hemisphere. Form the difference in Q62 before converting to float.
use super::LensDistortionGrade;
use std::f64::consts::FRAC_PI_2;

const ONE: u64 = 1 << 62;
const LOW_BITS: u32 = 14;
const STEP: u32 = 1 << LOW_BITS;
const FLOOR: f64 = 1. / ((1u64 << 52) as f64);
pub(super) const OUTSIDE_GAIN: f64 = (1u64 << 60) as f64;

struct Plan {
    size: [usize; 2],
    centre: [f64; 2],
    taps: usize,
    focal: f64,
    scale: f64,
    inverse: bool,
    horizon: Option<f64>,
    first: u32,
    last: u32,
}

// Direct keys use 23 significand bits. Inverse keys are in (0,1] so
// seven exponent bits suffice, leaving two guard bits near the pole.
fn key(value: f64, inverse: bool) -> u32 {
    let bits = (value.max(FLOOR) as f32).to_bits();
    if inverse {
        bits << 2
    } else {
        bits << 1
    }
}

impl Plan {
    fn new(grade: LensDistortionGrade, width: usize, height: usize) -> Self {
        let centre = grade.projected_centre(width, height);
        let size = [width, height];
        let taps = grade.samples_per_axis() as usize;
        let focal = grade.focal_length(width, height).unwrap_or(1.);
        let scale = grade.scale(width, height, focal);
        let pole = if grade.invert {
            focal * FRAC_PI_2 / scale
        } else {
            0.
        };
        let mut near = 0.;
        let mut far = 0.;
        let mut max_gain = 1.0f64;
        let edge = if taps == 2 { 0.25 } else { 0. };
        for i in 0..2 {
            let left = -edge;
            let right = (size[i] - 1) as f64 + edge;
            let c = centre[i];
            let closest =
                left + ((c.clamp(left, right) - left) * taps as f64).round() / taps as f64;
            near += (closest - c).powi(2);
            far += (left - c).abs().max((right - c).abs()).powi(2);
            let nearest = if closest == c {
                1. / taps as f64
            } else {
                (closest - c).abs()
            };
            max_gain = max_gain.max(1. + size[i] as f64 / nearest);
        }
        // The exact centre has zero displacement for every gain.
        if near == 0. {
            near = (1. / taps as f64).powi(2).min(far);
        }
        // For a narrow field with a distant centre, 1 - r²/pole² would
        // discard the small displacement we need. Use squared distance
        // directly while the whole image lies safely inside the hemisphere.
        let horizon = (grade.invert && far >= 0.5 * pole * pole).then_some(pole);
        let (lo, hi) = if let Some(pole) = horizon {
            // gain >= scale/(4*x) for 0<x<=1. Once even the smallest
            // nonzero axis distance reaches an edge, larger gains give
            // exactly the same clamped bilinear taps on this raster.
            let saturated = (scale / (4. * max_gain)).min(1.);
            (
                (1. - far / (pole * pole)).max(saturated),
                (1. - near / (pole * pole)).max(saturated),
            )
        } else {
            (near, far)
        };
        let first = key(lo, horizon.is_some()) & !(STEP - 1);
        let last = key(hi, horizon.is_some()) | (STEP - 1);
        Self {
            size,
            centre,
            taps,
            focal,
            scale,
            inverse: grade.invert,
            horizon,
            first,
            last,
        }
    }

    fn segments(&self) -> usize {
        ((self.last - self.first) / STEP + 1) as usize
    }

    fn axis_count(&self) -> usize {
        (self.size[0] + self.size[1]) * self.taps
    }

    fn bytes(&self) -> u64 {
        16 * (2 + self.segments() as u64 + self.axis_count() as u64)
    }

    fn axis(&self, dim: usize, i: usize) -> Axis {
        let d = (i as f64 + 0.5) / self.taps as f64 - 0.5 - self.centre[dim];
        let square = if let Some(pole) = self.horizon {
            (((d / pole).powi(2).min(1.)) * ONE as f64).round() as u64
        } else {
            u64::from(((d * d) as f32).to_bits())
        };
        Axis { delta: d as f32, square }
    }

    fn response(&self, bits: u32) -> f64 {
        let x = f64::from(f32::from_bits(
            bits >> if self.horizon.is_none() { 1 } else { 2 },
        ));
        if !self.inverse {
            let ratio = x.sqrt() / self.focal;
            self.scale * (ratio.atan() / ratio)
        } else if self.horizon.is_none() {
            let angle = x.sqrt() * self.scale / self.focal;
            self.scale * (angle.tan() / angle)
        } else if x >= 1. {
            self.scale
        } else {
            let z = (1. - x).sqrt();
            let angle = FRAC_PI_2 * z;
            // cot(pi/2 - angle), rationalizing 1 - sqrt(1-x) to avoid
            // cancellation in the last few samples before the horizon.
            let tangent = if x < 0.5 {
                (FRAC_PI_2 * x / (1. + z)).tan().recip()
            } else {
                angle.tan()
            };
            self.scale * (tangent / angle)
        }
    }

    fn curve(&self) -> impl ExactSizeIterator<Item = Segment> + '_ {
        let mut a = self.response(self.first);
        (0..self.segments()).map(move |i| {
            let b = self.response(self.first + (i as u32 + 1) * STEP);
            let segment = Segment::new(a, b);
            a = b;
            segment
        })
    }

    fn index(&self, x: Axis, y: Axis) -> u32 {
        let bits = if self.horizon.is_none() {
            (f32::from_bits(x.square as u32) + f32::from_bits(y.square as u32)).to_bits() << 1
        } else {
            remainder_bits(ONE.saturating_sub(x.square + y.square))
        };
        bits.clamp(self.first, self.last) - self.first
    }
}

// Assemble the positive float directly. CPU and shader must truncate the
// same low bits even if a device rounds u32 -> f32 conversions differently.
fn remainder_bits(value: u64) -> u32 {
    if value == 0 {
        return 0;
    }
    let e = value.ilog2();
    let normalized = if e >= 25 {
        value >> (e - 25)
    } else {
        value << (25 - e)
    };
    ((e + 65) << 25) | (normalized as u32 & 0x1ffffff)
}

#[derive(Clone, Copy)]
struct Axis {
    square: u64,
    delta: f32,
}

// Store gain near the optical centre, or displacement from the pixel when
// close to identity. A shared binary exponent per segment lets interpolation
// be integer-exact on both backends, including across powers of two.
#[derive(Clone, Copy)]
struct Segment {
    a: i32,
    delta: i32,
    scale: f32,
    centred: bool,
}

impl Segment {
    fn new(mut a: f64, mut b: f64) -> Self {
        let centred = a.max(b) < 0.5;
        if !centred {
            a -= 1.;
            b -= 1.;
        }
        let exponent = ((a.abs().max(b.abs()).to_bits() >> 52) as i32 - 1023 - 29).max(-126);
        let scale = f32::from_bits(((exponent + 127) as u32) << 23);
        let quantize = |v: f64| (v / f64::from(scale)).round() as i32;
        let a = quantize(a);
        Self { a, delta: quantize(b) - a, scale, centred }
    }

    fn evaluate(self, key: u32) -> f32 {
        let t = key & (STEP - 1);
        let step = (i64::from(self.delta) * i64::from(t) / (1 << LOW_BITS)) as i32;
        (self.a + step) as f32 * self.scale
    }
}

impl LensDistortionGrade {
    /// Projected axis samples and the active interval of the radial curve.
    pub fn gpu_upload_bytes(&self, width: u32, height: u32) -> u64 {
        if width == 0 || height == 0 {
            return 0;
        }
        if self.is_identity() {
            // The storage binding needs one runtime-array element.
            return 48;
        }
        Plan::new(*self, width as usize, height as usize).bytes()
    }

    pub(crate) fn projection_bytes(&self, width: u32, height: u32) -> usize {
        if self.is_identity() || width == 0 || height == 0 {
            return 0;
        }
        let plan = Plan::new(*self, width as usize, height as usize);
        plan.segments() * std::mem::size_of::<Segment>()
            + plan.axis_count().saturating_mul(std::mem::size_of::<Axis>())
    }

    /// Eight header words, four per segment and four per projected subpixel
    /// column or row. No per-pixel coordinates or source pixels are uploaded.
    pub fn gpu_words(&self, width: u32, height: u32) -> Option<Vec<u32>> {
        if width == 0 || height == 0 {
            return None;
        }
        if self.is_identity() {
            return Some(vec![0; 12]);
        }
        let plan = Plan::new(*self, width as usize, height as usize);
        let bytes = plan.bytes();
        if bytes > u64::from(u32::MAX) {
            return None;
        }
        let mut out = Vec::new();
        out.try_reserve_exact((bytes / 4) as usize).ok()?;
        out.extend([
            plan.first,
            plan.last,
            plan.segments() as u32,
            plan.taps as u32,
            (plan.centre[0] as f32).to_bits(),
            (plan.centre[1] as f32).to_bits(),
            u32::from(plan.horizon.is_some()),
            0,
        ]);
        for s in plan.curve() {
            out.extend([
                s.a as u32,
                s.delta as u32,
                s.scale.to_bits(),
                u32::from(s.centred),
            ]);
        }
        for dim in 0..2 {
            for i in 0..plan.size[dim] * plan.taps {
                let a = plan.axis(dim, i);
                out.extend([
                    a.square as u32,
                    (a.square >> 32) as u32,
                    a.delta.to_bits(),
                    0,
                ]);
            }
        }
        (out.len() * 4 == bytes as usize).then_some(out)
    }
}

// Q24 offsets are added to the pixel index only after the integer and
// fractional parts have been separated. Saturation is outside any texture.
fn fixed(value: f32) -> i64 {
    (value.clamp(-134217728., 134217728.) * 16777216.) as i64
}

pub(super) fn render<const STRAIGHT: bool, E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: LensDistortionGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let Some(total) = width.checked_mul(height) else {
        return Ok(false);
    };
    if total == 0 || pixels.len() != total {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    checkpoint()?;
    let plan = Plan::new(grade, width, height);
    let mut curve = Vec::new();
    if curve.try_reserve_exact(plan.segments()).is_err() {
        return Ok(false);
    }
    curve.extend(plan.curve());
    let mut axes = Vec::new();
    let mut output = Vec::new();
    if axes.try_reserve_exact(plan.axis_count()).is_err()
        || output.try_reserve_exact(total).is_err()
    {
        return Ok(false);
    }
    for dim in 0..2 {
        for i in 0..plan.size[dim] * plan.taps {
            if i % 4096 == 0 {
                checkpoint()?;
            }
            axes.push(plan.axis(dim, i));
        }
    }
    output.resize(total, [0.; 4]);
    let (cols, rows) = axes.split_at(width * plan.taps);
    let centre = plan.centre.map(|v| fixed(v as f32));
    let sub = |i: usize| {
        if plan.taps == 1 {
            0
        } else if i == 0 {
            -(1 << 22)
        } else {
            1 << 22
        }
    };
    crate::parallel::render_controlled::<4096, _, _, _>(
        &mut output,
        |start, mut block| {
            let (mut row, mut base) = (start / width, start % width);
            while !block.is_empty() {
                let (line, rest) = block.split_at_mut(block.len().min(width - base));
                let ys = &rows[row * plan.taps..(row + 1) * plan.taps];
                for (i, pixel) in line.iter_mut().enumerate() {
                    let col = base + i;
                    let xs = &cols[col * plan.taps..(col + 1) * plan.taps];
                    let mut sum = [0f32; 4];
                    for (j, &y) in ys.iter().enumerate() {
                        for (i, &x) in xs.iter().enumerate() {
                            let key = plan.index(x, y);
                            let segment = curve[(key >> LOW_BITS) as usize];
                            let gain = segment.evaluate(key);
                            let [ox, oy] = if segment.centred {
                                [
                                    centre[0] - ((col as i64) << 24),
                                    centre[1] - ((row as i64) << 24),
                                ]
                            } else {
                                [sub(i), sub(j)]
                            };
                            let sample = crate::resample::sample_q24::<STRAIGHT>(
                                pixels,
                                width,
                                height,
                                col,
                                row,
                                [ox + fixed(x.delta * gain), oy + fixed(y.delta * gain)],
                            );
                            for c in 0..4 {
                                sum[c] += sample[c];
                            }
                        }
                    }
                    if plan.taps == 2 {
                        sum = sum.map(|v| v * 0.25);
                    }
                    *pixel = if STRAIGHT {
                        crate::coverage::straight_rgba_from_premultiplied(sum)
                    } else {
                        sum
                    };
                }
                row += 1;
                base = 0;
                block = rest;
            }
            Ok(())
        },
        |never: std::convert::Infallible| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    pixels.copy_from_slice(&output);
    Ok(true)
}
