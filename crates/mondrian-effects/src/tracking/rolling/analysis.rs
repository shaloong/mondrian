//! Pairwise motion estimation. Coarse and detailed runs both preserve
//! coverage, sample centers and the source working-space definition.
use super::super::{track_points, PointMatch, PointMatchMode, PointTrackingSettings};
use super::{
    check, grid, Estimate, PointTrackingFrame, Segment, TrackingError, LOCAL_UNITS, MAX_LOCAL,
};
use glam::DVec2;

/// Exact box integration of the complete field of view. A partly
/// transparent cell has only its covered samples in the color numerator.
pub(super) fn proxy(
    frame: PointTrackingFrame,
    detailed: bool,
    cancel: &mut impl FnMut() -> bool,
) -> Result<PointTrackingFrame, TrackingError> {
    check(cancel)?;
    let (width, height) = (frame.width(), frame.height());
    let max_edge = if detailed { 512 } else { 320 };
    let long = width.max(height);
    if long <= max_edge {
        return Ok(frame);
    }
    let reduce = |n: u32| ((n * max_edge + long / 2) / long).max(16);
    let (w, h) = (reduce(width), reduce(height));
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        check(cancel)?;
        let (top, bottom) = (y * height, (y + 1) * height);
        for x in 0..w {
            let (left, right) = (x * width, (x + 1) * width);
            let mut sum = [0.; 3];
            let mut mass = 0.;
            for j in top / h..bottom.div_ceil(h) {
                let dy = bottom.min((j + 1) * h) - top.max(j * h);
                for i in left / w..right.div_ceil(w) {
                    let p = frame.pixels()[(j * width + i) as usize];
                    if p[3] <= 0. {
                        continue;
                    }
                    let dx = right.min((i + 1) * w) - left.max(i * w);
                    let a = f64::from(dx * dy) * f64::from(p[3].min(1.));
                    mass += a;
                    for (v, c) in sum.iter_mut().zip(p) {
                        *v += a * f64::from(c);
                    }
                }
            }
            if mass < 0.5 * f64::from(width * height) {
                data.extend([0.; 4]);
            } else {
                data.extend(sum.map(|v| (v / mass) as f32));
                data.push((mass / f64::from(width * height)) as f32);
            }
        }
    }
    Ok(
        PointTrackingFrame::from_rgba_f32_controlled(w, h, &data, cancel)?
            .with_working_space(frame.working_space()),
    )
}

fn luma(p: [f32; 4], coeff: [f32; 3]) -> f64 {
    f64::from(p[0]) * f64::from(coeff[0])
        + f64::from(p[1]) * f64::from(coeff[1])
        + f64::from(p[2]) * f64::from(coeff[2])
}

// Use the smaller eigenvalue of the gradient tensor. A long straight
// edge alone cannot constrain motion along the edge.
fn corner(frame: &PointTrackingFrame, i: usize, coeff: [f32; 3]) -> f64 {
    let stride = frame.width() as usize;
    let read = |j| luma(frame.pixels()[j], coeff);
    let (mut xx, mut xy, mut yy) = (0., 0., 0.);
    for row in [i - stride, i, i + stride] {
        for k in row - 1..=row + 1 {
            if [k - 1, k + 1, k - stride, k + stride]
                .iter()
                .any(|&j| frame.pixels()[j][3] <= 0.)
            {
                return 0.;
            }
            let x = read(k + 1) - read(k - 1);
            let y = read(k + stride) - read(k - stride);
            xx += x * x;
            xy += x * y;
            yy += y * y;
        }
    }
    0.5 * (xx + yy - (xx - yy).hypot(2. * xy))
}

struct Seed {
    cell: usize,
    uv: [f32; 2],
}

fn select(
    frame: &PointTrackingFrame,
    detailed: bool,
    cancel: &mut impl FnMut() -> bool,
) -> Result<Vec<Seed>, TrackingError> {
    let [nx, ny] = grid(detailed);
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let coeff = frame.working_space().luminance_coefficients();
    let mut seeds = Vec::with_capacity(nx * ny);
    for gy in 0..ny {
        check(cancel)?;
        for gx in 0..nx {
            let yr = (gy * h / ny).max(6)..((gy + 1) * h / ny).min(h - 6);
            let xr = (gx * w / nx).max(6)..((gx + 1) * w / nx).min(w - 6);
            let mut score = 1e-9;
            let mut best = None;
            let dy = yr.len().div_ceil(9).max(1);
            let dx = xr.len().div_ceil(9).max(1);
            for y in yr.step_by(dy) {
                for x in xr.clone().step_by(dx) {
                    let value = corner(frame, y * w + x, coeff);
                    if value > score {
                        score = value;
                        best = Some([(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32]);
                    }
                }
            }
            if let Some(uv) = best {
                seeds.push(Seed { cell: gy * nx + gx, uv });
            }
        }
    }
    Ok(seeds)
}

// A large distribution change is a cut cue, not a motion estimate.
// Require independently failed correspondence evidence as well.
fn appearance_change(a: &PointTrackingFrame, b: &PointTrackingFrame) -> bool {
    let coeff = a.working_space().luminance_coefficients();
    let bin = |p: [f32; 4]| {
        if p[3] <= 0. {
            0
        } else {
            1 + (luma(p, coeff).asinh() * 12. + 4.).clamp(0., 30.) as usize
        }
    };
    let mut counts = [0i32; 32];
    let mut n = 0;
    let stride = a.pixels().len().div_ceil(2048);
    for (&first, &second) in a.pixels().iter().zip(b.pixels()).step_by(stride) {
        counts[bin(first)] += 1;
        counts[bin(second)] -= 1;
        n += 1;
    }
    counts.into_iter().map(i32::abs).sum::<i32>() * 10 > 13 * n
}

struct Pair {
    cell: usize,
    from: DVec2,
    delta: DVec2,
    weight: f64,
}

pub(super) fn measure(
    a: &PointTrackingFrame,
    b: &PointTrackingFrame,
    raster: [u32; 2],
    detailed: bool,
    cancel: &mut impl FnMut() -> bool,
) -> Result<Segment, TrackingError> {
    let seeds = select(a, detailed, cancel)?;
    if seeds.len() < 4 {
        return Ok(if appearance_change(a, b) {
            Segment::Cut
        } else {
            Segment::Insufficient
        });
    }
    let size = DVec2::from_array(raster.map(f64::from));
    let scale = DVec2::new(f64::from(a.width()), f64::from(a.height())) / size;
    let settings = PointTrackingSettings {
        search_radius: (a.width().max(a.height()) / 20).clamp(6, 24) as u16,
        mode: PointMatchMode::Luminance,
    };
    let mut pairs = Vec::with_capacity(seeds.len());
    for batch in seeds.chunks(10) {
        let positions = batch.iter().map(|p| p.uv).collect::<Vec<_>>();
        let observed = track_points(a, b, &positions, settings, &mut *cancel)?;
        for (seed, obs) in batch.iter().zip(observed) {
            let PointMatch::Tracked { position, confidence, round_trip_error_px } = obs else {
                continue;
            };
            if confidence < 0.55 {
                continue;
            }
            let uv = DVec2::from_array(seed.uv.map(f64::from));
            pairs.push(Pair {
                cell: seed.cell,
                from: (uv - DVec2::splat(0.5)) * size,
                delta: (DVec2::from_array(position.map(f64::from)) - uv) * size,
                weight: f64::from(confidence) / (1. + f64::from(round_trip_error_px).powi(2)),
            });
        }
    }
    if pairs.len() < 4 || pairs.len() * 3 < seeds.len() {
        return Ok(
            if pairs.len() * 6 < seeds.len() && (seeds.len() >= 8 || appearance_change(a, b)) {
                Segment::Cut
            } else {
                Segment::Insufficient
            },
        );
    }
    fit(&pairs, size, scale, detailed, cancel)
}

#[derive(Clone, Copy)]
struct Model {
    center: DVec2,
    linear: DVec2,
}

impl Model {
    fn residual(self, p: &Pair) -> DVec2 {
        p.delta - self.center - self.linear.rotate(p.from)
    }
}

fn solve(pairs: &[Pair], mask: u64) -> Option<Model> {
    let inliers = pairs
        .iter()
        .enumerate()
        .filter_map(|(i, p)| ((mask >> i) & 1 != 0).then_some(p));
    let (p, v, w) = inliers.clone().fold((DVec2::ZERO, DVec2::ZERO, 0.), |(p, v, w), x| {
        (p + x.from * x.weight, v + x.delta * x.weight, w + x.weight)
    });
    let (p, v) = (p / w, v / w);
    let mut linear = DVec2::ZERO;
    let mut norm = 0.;
    for x in inliers {
        let r = x.from - p;
        let d = x.delta - v;
        linear += DVec2::new(r.dot(d), r.perp_dot(d)) * x.weight;
        norm += x.weight * r.length_squared();
    }
    if norm <= 1e-9 {
        return None;
    }
    linear /= norm;
    Some(Model { center: v - linear.rotate(p), linear })
}

fn fit(
    pairs: &[Pair],
    size: DVec2,
    scale: DVec2,
    detailed: bool,
    cancel: &mut impl FnMut() -> bool,
) -> Result<Segment, TrackingError> {
    let mut best = (0u32, f64::INFINITY, 0u64);
    for (i, a) in pairs.iter().enumerate() {
        check(cancel)?;
        for b in &pairs[i + 1..] {
            let x = b.from - a.from;
            if (x / size).length_squared() < 0.12f64.powi(2) {
                continue;
            }
            let v = b.delta - a.delta;
            let linear = DVec2::new(x.dot(v), x.perp_dot(v)) / x.length_squared();
            if linear.length_squared() > 0.35f64.powi(2) {
                continue;
            }
            let m = Model { center: a.delta - linear.rotate(a.from), linear };
            let (mut mask, mut error) = (0u64, 0.);
            for (index, p) in pairs.iter().enumerate() {
                let d = (m.residual(p) * scale).length_squared();
                if d <= 2.25 {
                    mask |= 1u64 << index;
                    error += d;
                }
            }
            let count = mask.count_ones();
            if count > best.0 || (count == best.0 && error < best.1) {
                best = (count, error, mask);
            }
        }
    }
    let (support, _, mask) = best;
    if support < 4 || support as usize * 2 <= pairs.len() {
        return Ok(Segment::Insufficient);
    }
    let Some(model) = solve(pairs, mask) else {
        return Ok(Segment::Insufficient);
    };
    let [nx, ny] = grid(detailed);
    let mut local = vec![[0i16; 3]; nx * ny];
    let mut total = 0.;
    for (i, p) in pairs.iter().enumerate() {
        if mask >> i & 1 != 0 {
            total += p.weight;
        }
        let residual = model.residual(p) / size;
        let confidence = (p.weight * 255.).round() as i16;
        if residual.abs().max_element() <= f64::from(MAX_LOCAL) / LOCAL_UNITS && confidence > 0 {
            local[p.cell] = [
                (residual.x * LOCAL_UNITS).round() as i16,
                (residual.y * LOCAL_UNITS).round() as i16,
                confidence,
            ];
        }
    }
    let m = Estimate {
        center: (model.center / size).as_vec2().to_array(),
        linear: model.linear.as_vec2().to_array(),
        confidence: (total / pairs.len() as f64).clamp(0., 1.) as f32,
        support: support as u8,
        matched: pairs.len() as u8,
        local: local.into_boxed_slice(),
    };
    Ok(if m.valid(detailed, size.as_uvec2().to_array()) {
        Segment::Measured(m)
    } else {
        Segment::Insufficient
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_fit_recovers_rotation_and_scale_and_isolates_a_moving_patch() {
        let size = DVec2::new(320., 180.);
        let linear = DVec2::new(1.02 * 0.05f64.cos() - 1., 1.02 * 0.05f64.sin());
        let center = DVec2::new(4., -3.);
        let mut pairs = (0..20)
            .map(|cell| {
                let p =
                    DVec2::new((cell % 5) as f64 / 4., (cell / 5) as f64 / 3.) - DVec2::splat(0.5);
                let from = p * size;
                Pair {
                    cell,
                    from,
                    delta: center + linear.rotate(from),
                    weight: 1.,
                }
            })
            .collect::<Vec<_>>();
        pairs[4].delta.x += 8.;
        pairs[9].delta.x += 8.;
        let Segment::Measured(model) = fit(&pairs, size, DVec2::ONE, false, &mut || false).unwrap()
        else {
            panic!("well-conditioned camera motion")
        };
        assert_eq!(model.support, 18);
        assert_eq!(model.linear, linear.as_vec2().to_array());
        assert_eq!(model.center, (center / size).as_vec2().to_array());
        assert!(model.local[4][0] > 0 && model.local[9][0] > 0);
        assert_eq!(model.local[5], [0, 0, 255]);
        for p in &mut pairs {
            p.from = DVec2::ZERO;
        }
        assert!(matches!(
            fit(&pairs, size, DVec2::ONE, false, &mut || false).unwrap(),
            Segment::Insufficient
        ));
    }
}
