//! Portable f32 executor for the frozen face detection program.
use super::{FaceInference, FacePlan, FaceRegions, InferenceError, MAX_FACES};

pub(super) struct Scalar<'a, F>(&'a mut F);
impl<'a, F> Scalar<'a, F> {
    pub(super) fn new(checkpoint: &'a mut F) -> Self {
        Self(checkpoint)
    }
}

impl<E, F: FnMut() -> Result<(), E>> FaceInference for Scalar<'_, F> {
    type Error = InferenceError<E>;
    fn infer(&mut self, plan: &FacePlan, pixels: &[[f32; 4]]) -> Result<FaceRegions, Self::Error> {
        let size = plan.extent();
        if size.is_empty()
            || (size.width() as usize).checked_mul(size.height() as usize) != Some(pixels.len())
        {
            return Err(InferenceError::InvalidRaster);
        }
        let mut poll = || (self.0)().map_err(InferenceError::Interrupted);
        poll()?;
        let mut arena = vec![0.; plan.activation_len()];
        let weights = plan.weights();
        for step in plan.steps() {
            poll()?;
            let [kind, w, h, c, src, dst, ic, offset, skip, relu, fw, fh] =
                step.map(|v| v as usize);
            if kind == 6 {
                return Ok(decode(&arena, plan, step));
            }
            let len = w * h * c;
            if kind == 0 {
                let [sw, sh] = [size.width() as usize, size.height() as usize];
                for y in 0..fh {
                    if y % 16 == 0 {
                        poll()?;
                    }
                    let sy = (2 * y + 1) * sh / (2 * fh);
                    for x in 0..fw {
                        let sx = (2 * x + 1) * sw / (2 * fw);
                        let p = pixels[sy * sw + sx];
                        if p[3] <= 0. || !p.iter().all(|v| v.is_finite()) {
                            continue;
                        }
                        let first = (y * w + x) * 4;
                        for (value, row) in arena[first..first + 3]
                            .iter_mut()
                            .zip(weights[offset..].chunks_exact(4))
                        {
                            let t = (p[0] * row[0] + p[1] * row[1] + p[2] * row[2]).clamp(0., 1.);
                            let encoded = if t <= 0.0031308 {
                                12.92 * t
                            } else {
                                1.055 * t.powf(1. / 2.4) - 0.055
                            };
                            *value = (encoded * 255. + 0.5).floor();
                        }
                    }
                }
                continue;
            }
            if kind == 5 {
                for y in 0..h {
                    for x in 0..w {
                        let i = (y * w + x) * c;
                        let j = (y / 2 * (w / 2) + x / 2) * c;
                        for k in 0..c {
                            arena[dst + i + k] = arena[src + i + k] + arena[skip + j + k];
                        }
                    }
                }
                continue;
            }
            let (input, output) = if dst < src {
                let (left, right) = arena.split_at_mut(src);
                (&right[..], &mut left[dst..dst + len])
            } else {
                let (left, right) = arena.split_at_mut(dst);
                (&left[src..], &mut right[..len])
            };
            let parameters = &weights[offset..];
            for (y, row) in output.chunks_exact_mut(w * c).enumerate() {
                if y % 8 == 0 {
                    poll()?;
                }
                for (x, out) in row.chunks_exact_mut(c).enumerate() {
                    if kind == 4 {
                        let i = (y * 2 * w * 2 + x * 2) * c;
                        let j = i + 2 * w * c;
                        for k in 0..c {
                            out[k] = input[i + k]
                                .max(input[i + c + k])
                                .max(input[j + k])
                                .max(input[j + c + k]);
                        }
                        continue;
                    }
                    out.copy_from_slice(&parameters[..c]);
                    let kernel = &parameters[c..];
                    match kind {
                        2 => {
                            let first = (y * w + x) * ic;
                            point(&input[first..first + ic], kernel, out);
                        }
                        1 | 3 => {
                            let stride = if kind == 1 { 2 } else { 1 };
                            for dy in 0..3 {
                                let sy = (stride * y + dy).wrapping_sub(1);
                                if sy >= h * stride {
                                    continue;
                                }
                                for dx in 0..3 {
                                    let sx = (stride * x + dx).wrapping_sub(1);
                                    if sx >= w * stride {
                                        continue;
                                    }
                                    let i = (sy * w * stride + sx) * ic;
                                    let tap = (dy * 3 + dx) * c;
                                    if kind == 1 {
                                        point(&input[i..i + ic], &kernel[tap * ic..], out);
                                    } else {
                                        let values = &input[i..i + c];
                                        let factors = &kernel[tap..tap + c];
                                        for k in 0..c {
                                            out[k] += values[k] * factors[k];
                                        }
                                    }
                                }
                            }
                        }
                        _ => unreachable!("validated face kernel"),
                    }
                    if relu != 0 {
                        for value in out {
                            *value = value.max(0.);
                        }
                    }
                }
            }
        }
        unreachable!("a complete detector terminates in a decoder")
    }
}

#[inline]
fn point(pixel: &[f32], matrix: &[f32], out: &mut [f32]) {
    for (&value, row) in pixel.iter().zip(matrix.chunks_exact(out.len())) {
        for (dst, &weight) in out.iter_mut().zip(row) {
            *dst += value * weight;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Proposal {
    score: u32,
    bounds: [u32; 4],
}

fn overlaps(a: [u32; 4], b: [u32; 4]) -> bool {
    let area = |p: [u32; 4]| (p[2] - p[0]) * (p[3] - p[1]);
    let dx = a[2].min(b[2]).saturating_sub(a[0].max(b[0]));
    let dy = a[3].min(b[3]).saturating_sub(a[1].max(b[1]));
    let intersection = dx * dy;
    intersection * 10 > (area(a) + area(b) - intersection) * 3
}

fn decode(data: &[f32], plan: &FacePlan, step: &[u32; 12]) -> FaceRegions {
    let [_, w, h, _, s8, s32, _, _, s16, _, fw, fh] = *step;
    let mut proposals = [Proposal::default(); 32 * 32 + 16 * 16 + 8 * 8];
    let mut count = 0;
    for (stride, offset) in [(8, s8), (16, s16), (32, s32)] {
        let cols = w / stride;
        for i in 0..cols * (h / stride) {
            let start = offset as usize + i as usize * 8;
            let p = &data[start..start + 6];
            let sigmoid = |v: f32| 1. / (1. + (-v).exp());
            let score = ((sigmoid(p[0]) * sigmoid(p[1])).sqrt() * 1000. + 0.5) as u32;
            if score < 700 {
                continue;
            }
            let side = |grid: u32, delta: f32, log_size: f32, limit: u32| {
                let center = (grid as f32 + delta) * stride as f32;
                let half = log_size.exp() * stride as f32 * 0.5;
                [center - half, center + half].map(|v| ((v + 0.5) as u32).min(limit))
            };
            let [x0, x1] = side(i % cols, p[2], p[4], fw);
            let [y0, y1] = side(i / cols, p[3], p[5], fh);
            if x1 >= x0 + 4 && y1 >= y0 + 4 {
                proposals[count] = Proposal { score, bounds: [x0, y0, x1, y1] };
                count += 1;
            }
        }
    }
    // Stable highest score, with ties resolved by stride then raster order.
    let mut result = [[0; 4]; MAX_FACES];
    for k in 0..MAX_FACES {
        let mut best = Proposal::default();
        for candidate in &proposals[..count] {
            if candidate.score > best.score
                && !result[..k].iter().any(|&r| overlaps(r, candidate.bounds))
            {
                best = *candidate;
            }
        }
        if best.score == 0 {
            break;
        }
        result[k] = best.bounds;
    }
    let scale = |v: u32, size: u32, fit: u32| {
        ((u64::from(v) * u64::from(size) + u64::from(fit / 2)) / u64::from(fit)) as u32
    };
    result.map(|[x0, y0, x1, y1]| {
        [
            scale(x0, plan.extent.width(), fw),
            scale(y0, plan.extent.height(), fh),
            scale(x1, plan.extent.width(), fw),
            scale(y1, plan.extent.height(), fh),
        ]
    })
}
