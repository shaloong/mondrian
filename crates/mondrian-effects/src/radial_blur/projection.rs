//! Jitter selects a short interval of each tap's arc. Across that interval
//! the displacement is quadratic to subpixel accuracy. Quantize its three
//! coefficients once, so host and shader address exactly the same texels.
use super::{RadialBlurGrade, RadialBlurMode};

const BITS: u32 = 10;
const BINS: usize = 1 << (16 - BITS);
const SCALE: f64 = (1 << 29) as f64;
const BRANCH: i32 = i32::MAX;
type Cell = [[i32; 4]; 3];

struct Plan {
    grade: RadialBlurGrade,
    anchor: [i32; 2],
    residual: [f64; 2],
    shift: u32,
    span: f64,
    taps: usize,
}

impl Plan {
    fn new(grade: RadialBlurGrade, width: usize, height: usize) -> Self {
        let centre = grade.projected_centre(width, height);
        // Preserve an exact integral centre. With a very distant centre keep
        // the pixel arithmetic local and bake the translation in f64.
        let anchor = centre.map(|c| {
            if c.abs() <= 32767. {
                c.round() as i32
            } else {
                0
            }
        });
        let residual = std::array::from_fn(|i| f64::from(anchor[i]) - centre[i]);
        let local = residual.iter().all(|v| v.abs() <= 0.5);
        let span = match grade.mode {
            RadialBlurMode::Spin => f64::from(grade.amount) * std::f64::consts::PI / 500.,
            RadialBlurMode::Zoom => (f64::from(grade.amount) * 0.002).ln_1p(),
        };
        // Translation is Q24 near the anchor. For distant centres choose
        // enough integer bits to saturate beyond any reachable source edge.
        let motion = (residual[0].abs() + residual[1].abs()) * span;
        let extent = (width.max(height).max(32768) as f64) * 6.;
        let shift = if local {
            0
        } else {
            ((motion.min(extent) / 110.).log2().ceil() as u32).max(1)
        };
        Self {
            grade,
            anchor,
            residual,
            shift,
            span,
            taps: grade.taps() as usize,
        }
    }

    fn roots(&self) -> usize {
        self.taps * BINS
    }

    fn bytes(&self) -> usize {
        let mut count = 1 + self.roots();
        if self.shift != 0 {
            self.emit(&mut count, &mut |_, _| {});
        }
        count * std::mem::size_of::<Cell>()
    }

    fn packet(&self) -> Option<Vec<Cell>> {
        let mut data = Vec::new();
        let cells = self.bytes() / std::mem::size_of::<Cell>();
        data.try_reserve_exact(cells).ok()?;
        data.resize(cells, [[0; 4]; 3]);
        data[0][0] = [
            self.taps as i32,
            self.grade.seed as i32,
            self.anchor[0],
            self.anchor[1],
        ];
        data[0][1][0] = self.shift as i32;
        let mut count = 1 + self.roots();
        self.emit(&mut count, &mut |index, cell| data[index] = cell);
        debug_assert_eq!(count, data.len());
        Some(data)
    }

    fn emit(&self, count: &mut usize, write: &mut impl FnMut(usize, Cell)) {
        for bin in 0..BINS {
            for tap in 0..self.taps {
                let index = 1 + bin * self.taps + tap;
                // Expand from the nearest bin end on each half so both
                // inclusive jitter endpoints are represented exactly.
                let reverse = bin >= BINS / 2;
                let first = (bin as i32) << BITS;
                let k = if reverse {
                    first + (1 << BITS) - 1
                } else {
                    first
                };
                let phase = (tap as i32 * 2 - self.taps as i32) * 65535 + 2 * k;
                self.fill(
                    index,
                    (phase, if reverse { -1 } else { 1 }),
                    BITS,
                    count,
                    write,
                );
            }
        }
    }

    fn fill(
        &self,
        index: usize,
        phase: (i32, i32),
        bits: u32,
        count: &mut usize,
        write: &mut impl FnMut(usize, Cell),
    ) {
        if let Some(cell) = self.cell(phase, bits) {
            write(index, cell);
        } else {
            // Only a remote centre can require refinement, and only close
            // to an edge crossing. Keep adjacent children in one pair.
            debug_assert!(bits > 0);
            let first = *count;
            *count += 2;
            write(index, [[BRANCH, first as i32, 0, 0], [0; 4], [0; 4]]);
            self.fill(first, phase, bits - 1, count, write);
            self.fill(
                first + 1,
                (phase.0 + (phase.1 << bits), phase.1),
                bits - 1,
                count,
                write,
            );
        }
    }

    fn cell(&self, (phase, direction): (i32, i32), bits: u32) -> Option<Cell> {
        let unit = self.span / (2. * 65535. * self.taps as f64);
        let t = f64::from(phase) * unit;
        let step = if bits == 0 {
            0.
        } else {
            f64::from((2 * direction) << bits) * unit
        };
        let h = step * step * 0.5;
        // Real and imaginary parts of (M-I), dM and d²M/2, with M
        // the rotation or scale. Avoid cos(t)-1 and exp(t)-1 near zero.
        let (terms, bound) = match self.grade.mode {
            RadialBlurMode::Spin => {
                let (s, c) = if self.grade.amount == 1000.
                    && phase.unsigned_abs() == self.taps as u32 * 65535
                {
                    (0., -1.)
                } else {
                    t.sin_cos()
                };
                let a = if c < 0. {
                    c - 1.
                } else {
                    -2. * (t * 0.5).sin().powi(2)
                };
                ([[a, s], [-step * s, step * c], [-h * c, -h * s]], 1.)
            }
            RadialBlurMode::Zoom => {
                let a = t.exp_m1();
                ([[a, 0.], [step * (1. + a), 0.], [h * (1. + a), 0.]], 2.)
            }
        };
        let [x, y] = self.residual;
        // Fold the cubic term into the quadratic at half and full
        // phase. The remaining interpolation error stays below a Q29 unit.
        let [base, mut linear, mut quadratic] = terms;
        let sign = if self.grade.mode == RadialBlurMode::Spin {
            -1.
        } else {
            1.
        };
        for (slope, curve) in linear.iter_mut().zip(&mut quadratic) {
            let cubic = sign * *slope * h / 3.;
            *slope -= 0.5 * cubic;
            *curve += 1.5 * cubic;
        }
        let mut rows = [base, linear, quadratic]
            .map(|[a, b]| [a * SCALE, b * SCALE, a * x - b * y, a * y + b * x]);
        let scale = f64::from(1 << 24) / 2f64.powi(self.shift as i32);
        let limit = 1_900_000_000. / scale;
        for axis in 2..4 {
            let radius = match self.grade.mode {
                RadialBlurMode::Spin => x.abs() + y.abs(),
                RadialBlurMode::Zoom => self.residual[axis - 2].abs(),
            };
            let tail = bound * radius * step.abs() * h / 3.;
            let excursion = rows[1][axis].abs() + rows[2][axis].abs() + tail;
            if rows[0][axis].abs() - excursion >= limit {
                rows[0][axis] = rows[0][axis].signum() * limit;
                rows[1][axis] = 0.;
                rows[2][axis] = 0.;
            } else if tail > 1e-5 || excursion * scale > 1_900_000. {
                return None;
            }
            for row in &mut rows {
                row[axis] *= scale;
            }
        }
        // Even at the widest sweep the step is below 0.000768.
        // Multiplying either derivative by the 10-bit key fits in i32.
        Some(rows.map(|row| row.map(|v| v.round() as i32)))
    }
}

impl RadialBlurGrade {
    /// Storage including the control record. Shared with CPU scratch admission.
    pub fn projection_bytes(self, width: u32, height: u32) -> usize {
        if self.is_identity() {
            0
        } else {
            Plan::new(self, width as usize, height as usize).bytes()
        }
    }

    /// Control record followed by three signed vectors per interval. The
    /// device consumes the exact same table as the Float32 reference path.
    pub fn projection_packet(self, width: u32, height: u32) -> Option<Vec<[[i32; 4]; 3]>> {
        if width == 0 || height == 0 {
            return None;
        }
        if self.is_identity() {
            return Some(vec![[[0; 4]; 3]]);
        }
        Plan::new(self, width as usize, height as usize).packet()
    }
}

#[inline]
fn coefficients(data: &[Cell], mut index: usize, key: u32) -> [i32; 4] {
    let key = if key >= 32768 { 65535 - key } else { key };
    let mut bits = BITS;
    while data[index][0][0] == BRANCH {
        bits -= 1;
        index = data[index][0][1] as usize + ((key >> bits) & 1) as usize;
    }
    let [base, linear, curve] = data[index];
    let u = (key & ((1 << bits) - 1)) as i32;
    let half = (1 << bits) >> 1;
    std::array::from_fn(|i| {
        base[i] + (((linear[i] + ((curve[i] * u + half) >> bits)) * u + half) >> bits)
    })
}

#[inline]
fn displacement([a, b, x, y]: [i32; 4], dx: i64, dy: i64, shift: u32) -> [i64; 2] {
    let (a, b) = (i64::from(a), i64::from(b));
    [
        ((a * dx) >> 5) - ((b * dy) >> 5) + (i64::from(x) << shift),
        ((a * dy) >> 5) + ((b * dx) >> 5) + (i64::from(y) << shift),
    ]
}

pub(super) fn render<E>(
    frame: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: RadialBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    let plan = Plan::new(grade, width, height);
    let Some(data) = plan.packet() else {
        return Ok(false);
    };
    let mut source = Vec::new();
    if source.try_reserve_exact(frame.len()).is_err() {
        return Ok(false);
    }
    source.extend_from_slice(frame);
    crate::straight_alpha::premultiply_rgba_controlled(&mut source, checkpoint)?;
    let weight = 1. / plan.taps as f32;
    crate::parallel::render_strides_controlled(
        frame,
        (32768 / plan.taps).max(256),
        crate::parallel::worker_count(height.max(width)),
        |start, block| {
            for (i, pixel) in block.iter_mut().enumerate() {
                let (x, y) = ((start + i) % width, (start + i) / width);
                let key = super::phase_key(grade.seed, x, y);
                let first = 1 + (key >> BITS) as usize * plan.taps;
                let dx = x as i64 - i64::from(plan.anchor[0]);
                let dy = y as i64 - i64::from(plan.anchor[1]);
                let mut sum = [0f32; 4];
                for tap in first..first + plan.taps {
                    let offset = displacement(coefficients(&data, tap, key), dx, dy, plan.shift);
                    let sample =
                        crate::resample::sample_q24::<false>(&source, width, height, x, y, offset);
                    for c in 0..4 {
                        sum[c] += sample[c];
                    }
                }
                *pixel = crate::coverage::straight_rgba_from_premultiplied(sum.map(|v| v * weight));
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radial_projection_follows_the_analytic_sweep_at_bin_edges_and_distant_centres() {
        for mode in [RadialBlurMode::Spin, RadialBlurMode::Zoom] {
            for (amount, centre) in [
                (10., [4095.5, 2159.5]),
                (1000., [0., 0.]),
                (996.125, [32.75, -171.]),
                (0.0001, [100000000., -12345678.]),
                (127., [-2e6, 3e5]),
                (1., [0., -1e18]),
            ] {
                let grade = RadialBlurGrade::new(amount, centre, mode, false, 11).unwrap();
                let plan = Plan::new(grade, 8192, 4320);
                let data = plan.packet().unwrap();
                assert_eq!(data.len() * 48, grade.projection_bytes(8192, 4320));
                for tap in 0..plan.taps {
                    for key in [
                        0, 1, 347, 1023, 1024, 7219, 32767, 32768, 65113, 65534, 65535,
                    ] {
                        let index = 1 + (key >> BITS) as usize * plan.taps + tap;
                        let kernel = coefficients(&data, index, key);
                        let phase = (tap as f64 + key as f64 / 65535.) / plan.taps as f64 - 0.5;
                        let (a, b) = match mode {
                            RadialBlurMode::Spin => {
                                let t = phase * std::f64::consts::PI * f64::from(amount) / 500.;
                                (-2. * (t * 0.5).sin().powi(2), t.sin())
                            }
                            RadialBlurMode::Zoom => {
                                ((phase * (0.002 * f64::from(amount)).ln_1p()).exp_m1(), 0.)
                            }
                        };
                        for [x, y] in [[0, 0], [8191, 4319], [81, 121], [4096, 2160]] {
                            let delta = displacement(
                                kernel,
                                i64::from(x - plan.anchor[0]),
                                i64::from(y - plan.anchor[1]),
                                plan.shift,
                            );
                            let dx = f64::from(x) - f64::from(centre[0]);
                            let dy = f64::from(y) - f64::from(centre[1]);
                            for (i, d, limit) in
                                [(0, a * dx - b * dy, 8191.), (1, b * dx + a * dy, 4319.)]
                            {
                                let p = f64::from([x, y][i]);
                                let expected = (p + d).clamp(0., limit);
                                let actual = (p + delta[i] as f64 / 16777216.).clamp(0., limit);
                                assert!((expected-actual).abs()<if plan.shift==0 {0.00005}else{0.0005},
                                    "{grade:?} {tap} {key} {x},{y} axis {i}: {expected} vs {actual}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn radial_projection_respects_cancellation_and_preserves_the_centre() {
        let grade =
            RadialBlurGrade::new(1000., [51., 78.], RadialBlurMode::Spin, true, 77).unwrap();
        let mut image = vec![[2., -1., 4., 0.]; 111 * 97];
        image[78 * 111 + 51] = [-2., 1., 3., 0.5];
        let mut calls = 0;
        let result = render(&mut image, 111, 97, grade, &mut || {
            calls += 1;
            if calls == 4 {
                Err("stop")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("stop"));
        assert_eq!(calls, 4);
        assert!(super::super::radial_blur_frame_f32(
            &mut image, 111, 97, grade
        ));
        assert_eq!(image[78 * 111 + 51], [-2., 1., 3., 0.5]);
    }
}
