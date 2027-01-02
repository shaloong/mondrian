//! A bounded coarse-to-fine search. Every integer displacement in the
//! requested square is considered, including the two end points. Only
//! promising spatially distinct maxima pay the full template cost.
use super::*;

const EDGE: usize = 2 * PATCH as usize + 1;
pub(super) const MIN_VISIBLE: usize = EDGE * EDGE * 2 / 3;
const MAX_PEAKS: usize = 16;
const MIN_SCORE: f32 = 0.60;
const MIN_SEPARATION: f32 = 0.025;
const MIN_VARIANCE: f32 = 1e-10;
const MAX_RETURN_ERROR: f32 = 0.9;

#[derive(Clone, Copy)]
struct Tap {
    offset: usize,
    value: Vec4,
}

#[derive(Default)]
struct Template {
    taps: Vec<Tap>,
    energy: f32,
}
impl Template {
    fn prepare(
        &mut self,
        frame: &PointTrackingFrame,
        center: IVec2,
        channels: Channels,
        stride: usize,
        sparse: bool,
    ) -> Result<(), PointLoss> {
        self.taps.clear();
        let anchor = channels.read(frame.pixel(center));
        if anchor.w == 0. {
            return Err(PointLoss::Occluded);
        }
        let mut sum = Vec4::ZERO;
        let mut add = |i: i32, j: i32| {
            let value = channels.read(frame.pixel(center + IVec2::new(i - PATCH, j - PATCH)));
            if value.w > 0. {
                let value = value - anchor;
                sum += value;
                self.taps.push(Tap { offset: j as usize * stride + i as usize, value });
            }
        };
        if sparse {
            // One sample per stratum, alternating phases on both axes to
            // avoid sampling a regular checkerboard at only one phase.
            for j in 0..6 {
                for i in 0..6 {
                    add(i * 2 + ((j + i / 2) & 1), j * 2 + ((i + j / 2) & 1));
                }
            }
        } else {
            for j in 0..EDGE as i32 {
                for i in 0..EDGE as i32 {
                    add(i, j)
                }
            }
        }
        if self.taps.len() < (if sparse { 18 } else { MIN_VISIBLE }) {
            return Err(PointLoss::Occluded);
        }
        let mean = sum / self.taps.len() as f32;
        self.energy = 0.;
        for tap in &mut self.taps {
            tap.value -= mean;
            self.energy += tap.value.dot(tap.value);
        }
        if self.energy <= MIN_VARIANCE * self.taps.len() as f32 {
            return Err(PointLoss::InsufficientTexture);
        }
        Ok(())
    }

    /// Zero-mean normalized cross-correlation over the intersection of
    /// covered samples. Subtracting the center before accumulating moments
    /// avoids a loss of precision on modest texture over a bright DC level.
    #[inline]
    fn score(&self, window: &[Vec4], center: usize) -> f32 {
        let anchor = window[center];
        if anchor.w == 0. {
            return f32::NEG_INFINITY;
        }
        let mut sum = Vec4::ZERO;
        let mut square = 0.;
        let mut product = 0.;
        let mut excluded = Vec4::ZERO;
        let mut excluded_energy = 0.;
        let mut n = self.taps.len();
        for tap in &self.taps {
            let sample = window[tap.offset];
            if sample.w == 0. {
                excluded += tap.value;
                excluded_energy += tap.value.dot(tap.value);
                n -= 1;
                continue;
            }
            let d = sample - anchor;
            sum += d;
            square += d.dot(d);
            product += d.dot(tap.value);
        }
        if n * 4 < 3 * self.taps.len() {
            return f32::NEG_INFINITY;
        }
        let inv = 1. / n as f32;
        let a = self.energy - excluded_energy - excluded.dot(excluded) * inv;
        let b = square - sum.dot(sum) * inv;
        if a.min(b) <= MIN_VARIANCE * n as f32 {
            return f32::NEG_INFINITY;
        }
        let cross = product + sum.dot(excluded) * inv;
        (cross / (a.sqrt() * b.sqrt())).clamp(-1., 1.)
    }
}

#[derive(Clone, Copy)]
struct Peak {
    p: IVec2,
    score: f32,
}
#[derive(Clone, Copy)]
struct Estimate {
    index: IVec2,
    fraction: Vec2,
    quality: f32,
}

/// The correlation surface of a diagonal feature has coupled axes. Fit the
/// local quadratic in 2D, falling back to the one-dimensional fit if a tap
/// is missing near a frame edge or the peak has no stable negative Hessian.
fn subpixel(best: Peak, score_at: impl Fn(IVec2) -> f32) -> Vec2 {
    if best.score > 0.99999 {
        return Vec2::ZERO;
    }
    let offsets = |p| (score_at(best.p - p), score_at(best.p + p));
    let (l, r) = offsets(IVec2::X);
    let (u, d) = offsets(IVec2::Y);
    let (lu, rd) = offsets(IVec2::ONE);
    let (ld, ru) = offsets(IVec2::new(1, -1));
    let xx = l + r - 2. * best.score;
    let yy = u + d - 2. * best.score;
    let xy = ((lu + rd) - (ld + ru)) * 0.25;
    let det = xx * yy - xy * xy;
    if xx < 0. && yy < 0. && det.is_finite() && det > 1e-6 {
        let x = (l - r) * 0.5;
        let y = (u - d) * 0.5;
        let delta = Vec2::new(yy * x - xy * y, xx * y - xy * x) / det;
        return delta.clamp(Vec2::splat(-0.5), Vec2::splat(0.5));
    }
    let axis = |a: f32, b: f32| {
        super::super::refine_peak(f64::from(a), f64::from(best.score), f64::from(b)) as f32
    };
    Vec2::new(axis(l, r), axis(u, d))
}
enum Rejection {
    Loss(PointLoss),
    Abort(TrackingError),
}
impl From<PointLoss> for Rejection {
    fn from(loss: PointLoss) -> Self {
        Self::Loss(loss)
    }
}
impl From<TrackingError> for Rejection {
    fn from(error: TrackingError) -> Self {
        Self::Abort(error)
    }
}

/// A single reusable map tile and score plane. Neither size depends on the
/// frame extent or track count. The largest tile is (401+2+12)^2 texels.
#[derive(Default)]
pub(super) struct Workspace {
    tile: Vec<Vec4>,
    scores: Vec<f32>,
    template: Template,
    peaks: Vec<Peak>,
}

impl Workspace {
    pub(super) fn track(
        &mut self,
        reference: &PointTrackingFrame,
        candidate: &PointTrackingFrame,
        point: Vec2,
        channels: Channels,
        radius: u16,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<PointMatch, TrackingError> {
        if point.min_element() < 0. || point.max_element() > 1. {
            return Ok(PointMatch::Lost(PointLoss::OutOfBounds));
        }
        let size = reference.size().as_vec2();
        let pixel = point * size - Vec2::splat(0.5);
        let center = pixel.round().as_ivec2();
        if !reference.contains_patch(center) {
            return Ok(PointMatch::Lost(PointLoss::OutOfBounds));
        }
        let radius = i32::from(radius);
        let forward = match self.search(reference, candidate, center, channels, radius, canceled) {
            Ok(found) => found,
            Err(Rejection::Loss(reason)) => return Ok(PointMatch::Lost(reason)),
            Err(Rejection::Abort(error)) => return Err(error),
        };
        let reverse = match self.search(
            candidate,
            reference,
            forward.index,
            channels,
            radius,
            canceled,
        ) {
            Ok(found) => found,
            Err(Rejection::Loss(reason)) => return Ok(PointMatch::Lost(reason)),
            Err(Rejection::Abort(error)) => return Err(error),
        };
        let displacement = (forward.index - center).as_vec2() + forward.fraction;
        let back = (reverse.index - forward.index).as_vec2() + reverse.fraction;
        let residual = (displacement + back).length();
        if residual > MAX_RETURN_ERROR {
            return Ok(PointMatch::Lost(PointLoss::Inconsistent));
        }
        let delta = (displacement - back) * 0.5;
        if delta.abs().max_element() > radius as f32 + 0.05 {
            return Ok(PointMatch::Lost(PointLoss::OutOfBounds));
        }
        // Numerical jitter at an inclusive endpoint must never publish a
        // motion outside the requested search box.
        let limit = Vec2::splat(radius as f32);
        let delta = delta.clamp(-limit, limit);
        let next = pixel + delta;
        if !candidate.contains_patch(next.round().as_ivec2()) {
            return Ok(PointMatch::Lost(PointLoss::OutOfBounds));
        }
        Ok(PointMatch::Tracked {
            position: (point + delta / size).to_array(),
            confidence: forward.quality.min(reverse.quality) * (1. - 0.25 * residual),
            round_trip_error_px: residual,
        })
    }

    fn search(
        &mut self,
        reference: &PointTrackingFrame,
        candidate: &PointTrackingFrame,
        center: IVec2,
        channels: Channels,
        radius: i32,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<Estimate, Rejection> {
        let limit = candidate.size() - IVec2::splat(PATCH + 1);
        let lo = (center - IVec2::splat(radius)).max(IVec2::splat(PATCH));
        let hi = (center + IVec2::splat(radius)).min(limit);
        let start = (lo - IVec2::ONE).max(IVec2::splat(PATCH));
        let end = (hi + IVec2::ONE).min(limit);
        let origin = start - IVec2::splat(PATCH);
        let size = end - start + IVec2::splat(EDGE as i32);
        let stride = size.x as usize;
        self.template.prepare(reference, center, channels, stride, true)?;
        self.tile.clear();
        self.tile.reserve_exact(stride * size.y as usize);
        let mut any_coverage = false;
        for row in 0..size.y {
            check(canceled)?;
            let offset = (origin.y + row) as usize * candidate.width as usize + origin.x as usize;
            for &pixel in &candidate.rgba[offset..offset + stride] {
                any_coverage |= pixel[3] > 0.;
                self.tile.push(channels.read(pixel));
            }
        }
        if !any_coverage {
            return Err(PointLoss::Occluded.into());
        }
        let index = |p: IVec2| (p.y - start.y) as usize * stride + (p.x - start.x) as usize;
        let mid = PATCH as usize * (stride + 1);
        let cols = (hi.x - lo.x + 1) as usize;
        self.scores.clear();
        self.scores.reserve_exact(cols * (hi.y - lo.y + 1) as usize);
        for y in lo.y..=hi.y {
            check(canceled)?;
            let first = index(IVec2::new(lo.x, y));
            for offset in first..first + cols {
                self.scores.push(self.template.score(&self.tile[offset..], mid));
            }
        }

        self.peaks.clear();
        for y in lo.y..=hi.y {
            check(canceled)?;
            for x in lo.x..=hi.x {
                let pos = (y - lo.y) as usize * cols + (x - lo.x) as usize;
                let score = self.scores[pos];
                if score < 0.1
                    || self.peaks.len() == MAX_PEAKS && score <= self.peaks[MAX_PEAKS - 1].score
                {
                    continue;
                }
                if (x > lo.x && self.scores[pos - 1] > score)
                    || (x < hi.x && self.scores[pos + 1] > score)
                    || (y > lo.y && self.scores[pos - cols] > score)
                    || (y < hi.y && self.scores[pos + cols] > score)
                {
                    continue;
                }
                let rank = self.peaks.partition_point(|p| p.score >= score);
                self.peaks.insert(rank, Peak { p: IVec2::new(x, y), score });
                self.peaks.truncate(MAX_PEAKS);
            }
        }

        self.template.prepare(reference, center, channels, stride, false)?;
        let score_at = |p: IVec2| {
            if p.cmplt(start).any() || p.cmpgt(end).any() {
                return f32::NEG_INFINITY;
            }
            self.template.score(&self.tile[index(p)..], mid)
        };
        let mut maxima = Vec::with_capacity(self.peaks.len());
        for peak in &self.peaks {
            check(canceled)?;
            let mut best = Peak { p: peak.p, score: f32::NEG_INFINITY };
            for y in -1..=1 {
                for x in -1..=1 {
                    let p = peak.p + IVec2::new(x, y);
                    let score = score_at(p);
                    if score > best.score {
                        best = Peak { p, score }
                    }
                }
            }
            maxima.push(best);
        }
        let Some(best) = maxima.iter().max_by(|a, b| a.score.total_cmp(&b.score)) else {
            return Err(PointLoss::LowConfidence.into());
        };
        if best.p.cmplt(lo).any() || best.p.cmpgt(hi).any() {
            return Err(PointLoss::OutOfBounds.into());
        }
        if best.score < MIN_SCORE {
            return Err(PointLoss::LowConfidence.into());
        }
        let second = maxima
            .iter()
            .filter(|peak| (peak.p - best.p).abs().max_element() > 2)
            .map(|peak| peak.score)
            .fold(-1., f32::max);
        let margin = best.score - second;
        if margin < MIN_SEPARATION {
            return Err(PointLoss::Ambiguous.into());
        }
        Ok(Estimate {
            index: best.p,
            fraction: subpixel(*best, score_at),
            quality: best.score * (margin / 0.15).min(1.),
        })
    }
}
