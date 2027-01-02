//! Inlier residuals describe motion *after* global registration. Keep a
//! bounded quantized lattice, never the original feature set or its images.
use super::{
    elapsed_seconds, scan, Pose, StabilizationLink, StabilizationPath, StabilizationSampling,
    StabilizationSource, StabilizationWarp, TimelineTime, TrackingQuality,
};
use crate::{
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliarySampling, EffectFloatFrameError,
    EffectFloatFrameView,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const N: usize = 16;
const PRECISION: f32 = 2048.;
const MAX_RESIDUAL: i16 = 4096;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ResidualGrid([[i16; 2]; N]);

pub(super) fn reliable(q: TrackingQuality) -> bool {
    q.inlier_features >= 8
        && q.inlier_ratio >= 0.6
        && q.feature_coverage >= 0.08
        && q.rms_error_px <= 1.5
}

impl ResidualGrid {
    pub(super) fn valid(self, link: StabilizationLink) -> bool {
        self == Self::default()
            || (matches!(link,StabilizationLink::Measured(q) if reliable(q))
                && self.0.iter().flatten().all(|v| v.unsigned_abs() <= MAX_RESIDUAL as u16))
    }

    pub(super) fn measure(
        matches: &[crate::tracking::Match],
        [a, b, x, c, d, y, p, q, w]: [f64; 9],
        raster: [u32; 2],
        quality: TrackingQuality,
    ) -> Self {
        if !reliable(quality) {
            return Self::default();
        }
        let mut sums = [[0.; 3]; N];
        for pair in matches {
            let [u, v] = pair.from;
            let den = p * u + q * v + w;
            if den <= 1e-6 {
                continue;
            }
            let [tx, ty] = pair.to;
            let dx = (tx - (a * u + b * v + x) / den) * f64::from(raster[0]);
            let dy = (ty - (c * u + d * v + y) / den) * f64::from(raster[1]);
            // Compact support in both residual and image space. A moving
            // foreground or an isolated match cannot drag a whole grid cell.
            let trust = 1. - (dx * dx + dy * dy) / 4.;
            if trust <= 0. {
                continue;
            }
            for (i, sum) in sums.iter_mut().enumerate() {
                let sx = tx - (i % 4) as f64 / 3.;
                let sy = ty - (i / 4) as f64 / 3.;
                let weight = trust * (1. - (sx * sx + sy * sy) / 0.16).max(0.).powi(2);
                sum[0] += weight * dx;
                sum[1] += weight * dy;
                sum[2] += weight;
            }
        }
        Self(sums.map(|[x, y, n]| {
            if n <= 2. {
                return [0; 2];
            }
            let gain = ((n - 2.) / 2.).min(1.) * f64::from(PRECISION) / n;
            [x, y].map(|v| (v * gain).round() as i16)
        }))
    }
}

type Grid = [[f32; 2]; N];
fn project(warp: StabilizationSampling, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
    let [a, b, tx, c, d, ty, p, q, w] = warp.matrix;
    let den = p * x + q * y + w;
    if den <= 1e-6 {
        return None;
    }
    Some([(a * x + b * y + tx) / den, (c * x + d * y + ty) / den])
}
fn inside([x, y]: [f32; 2]) -> bool {
    x.abs() <= 0.500001 && y.abs() <= 0.500001
}

impl StabilizationPath {
    // Subtract the time-interpolated local trend on the two adjacent
    // measured intervals. Constant local velocity produces no deformation.
    fn correction_at(&self, index: usize, gain: f32) -> Grid {
        let current = self.samples[index];
        let Some(next) = self.samples.get(index + 1).filter(|s| s.reliable && current.reliable)
        else {
            return [[0.; 2]; N];
        };
        let prev = self.samples[index - 1];
        let phase =
            elapsed_seconds(current.time, prev.time) / elapsed_seconds(next.time, prev.time);
        std::array::from_fn(|i| {
            std::array::from_fn(|k| {
                let a = f64::from(current.residual.0[i][k]);
                let b = f64::from(next.residual.0[i][k]);
                let d = (a - phase * (a + b)) as f32;
                // The boundary fade and lattice slopes remain subcritical even
                // on very small analysis grids.
                (d * gain / (PRECISION * self.raster[k] as f32)).clamp(-0.02, 0.02)
            })
        })
    }

    pub(crate) fn reproject(
        &self,
        warp: &StabilizationWarp,
        time: TimelineTime,
        earliest: TimelineTime,
        limit: TimelineTime,
        strength: f32,
        feather: f32,
    ) -> Option<StabilizationReprojection> {
        if (strength == 0. && limit.is_zero()) || warp.sampling.matrix[8] == 0. {
            return None;
        }
        let index = self.samples.partition_point(|s| s.time <= time).checked_sub(1)?;
        let current = self.samples[index];
        let mut pose = current.pose;
        let mut local = if strength > 0. {
            self.correction_at(index, strength)
        } else {
            [[0.; 2]; N]
        };
        if let Some(next) =
            self.samples.get(index + 1).filter(|s| !s.starts_segment && time > current.time)
        {
            if !next.reliable {
                return None;
            }
            let phase =
                elapsed_seconds(time, current.time) / elapsed_seconds(next.time, current.time);
            for (a, b) in pose.0.iter_mut().zip(next.pose.0) {
                *a += (b - *a) * phase;
            }
            if strength > 0. {
                for (a, b) in local.iter_mut().zip(self.correction_at(index + 1, strength)) {
                    for k in 0..2 {
                        a[k] += (b[k] - a[k]) * phase as f32;
                    }
                }
            }
        }
        let mut result = StabilizationReprojection {
            source: warp.source,
            current: warp.sampling,
            local,
            history: None,
            feather: 0.,
        };
        if limit.is_negative() && current.reliable && !warp.sampling.is_identity() {
            let first = self.samples[..index]
                .partition_point(|s| {
                    s.time < earliest
                        || s.time.checked_sub(time).map_or(true, |delta| delta < limit)
                })
                .max(current.trusted_start);
            result.history = result.choose_history(
                &self.samples[first..index],
                pose,
                time,
                f64::from(self.raster[0]) / f64::from(self.raster[1]),
            );
            if result.history.is_some() {
                result.feather = feather;
            }
        }
        (result.history.is_some() || local != [[0.; 2]; N]).then_some(result)
    }
}

/// Immutable inverse maps for a stabilized frame. The only possible second
/// raster is one measured input from this same Clip and camera segment.
#[derive(Debug, Clone, PartialEq)]
pub struct StabilizationReprojection {
    source: Option<StabilizationSource>,
    current: StabilizationSampling,
    history: Option<(TimelineTime, StabilizationSampling)>,
    local: Grid,
    feather: f32,
}

impl StabilizationReprojection {
    pub(crate) fn source(&self) -> Option<StabilizationSource> {
        self.source
    }
    pub(crate) fn as_warp(self: &Arc<Self>) -> StabilizationWarp {
        StabilizationWarp {
            sampling: self.current,
            source: self.source,
            reprojection: Some(Arc::clone(self)),
        }
    }
    /// Exact displacement of the upstream history read, if a useful
    /// same-segment candidate was found.
    pub fn history_offset(&self) -> Option<TimelineTime> {
        self.history.map(|h| h.0)
    }

    fn choose_history(
        &self,
        samples: &[super::PreparedSample],
        pose: Pose,
        time: TimelineTime,
        aspect: f64,
    ) -> Option<(TimelineTime, StabilizationSampling)> {
        // Score only newly visible coverage. Inspect at most 32 poses and
        // transport exactly one raster. Ties favour the nearest time.
        let mut gaps = [[0.; 2]; 128];
        let mut n = 0;
        for i in 0..8 {
            let d = i as f32 / 4. - 1.;
            for point in [[d, -1.], [1., d], [-d, 1.], [-1., -d]] {
                if let Some(z) = project(self.current, point.map(|v| v * 0.5))
                    && scan::observe(z, self.current.scan).is_some_and(|obs| !inside(obs))
                {
                    // A previous frame can supply the inner strip even
                    // when no available view reaches the outermost corner.
                    // Probe radial positions within the exposed strip so
                    // the best partial recovery still earns a history read.
                    let (mut lo, mut hi) = (0., 1.);
                    let along = |t| project(self.current, point.map(|v| v * 0.5 * t));
                    for _ in 0..10 {
                        let mid = 0.5 * (lo + hi);
                        if along(mid)
                            .and_then(|p| scan::observe(p, self.current.scan))
                            .is_some_and(inside)
                        {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    for t in [0.125, 0.5, 0.875, 1.] {
                        gaps[n] = along(hi + t * (1. - hi)).unwrap_or(z);
                        n += 1;
                    }
                }
            }
        }
        if n == 0 {
            return None;
        }
        let count = samples.len().min(32);
        let mut best = 0;
        let mut choice = None;
        for i in 0..count {
            let index = samples.len() - 1 - i * (samples.len() - 1) / (count - 1).max(1);
            let candidate = samples[index];
            let Some(mut view) = candidate.pose.correction(pose, aspect, false) else {
                continue;
            };
            view.scan = candidate.view.scan;
            let Ok(warp) = StabilizationWarp::new(view) else {
                continue;
            };
            let history = warp.sampling;
            let score = gaps[..n]
                .iter()
                .filter(|&&z| {
                    project(history, z)
                        .and_then(|p| scan::observe(p, history.scan))
                        .is_some_and(inside)
                })
                .count();
            if score > best
                && let Ok(offset) = candidate.time.checked_sub(time)
            {
                best = score;
                choice = Some((offset, history));
                if score == n {
                    break;
                }
            }
        }
        choice
    }

    /// Two projective cameras with readout fields, 16 residual vectors and
    /// the history/feather flags. Device code consumes the same f32 values.
    pub fn gpu_controls(&self) -> [[f32; 4]; 17] {
        let mut controls = [[0.; 4]; 17];
        let mut encode = |index: usize, warp: StabilizationSampling| {
            let [a, b, tx, c, d, ty, p, q, w] = warp.matrix;
            let [dx, dy, xx, xy, yx, yy, axis] = warp.scan;
            controls[index..index + 4].copy_from_slice(&[
                [a, b, tx, p],
                [c, d, ty, q],
                [w, dx, dy, axis],
                [xx, xy, yx, yy],
            ]);
        };
        encode(0, self.current);
        if let Some((_, history)) = self.history {
            encode(4, history);
        }
        for (i, v) in self.local.iter().enumerate() {
            let j = 2 * (i % 2);
            controls[8 + i / 2][j..j + 2].copy_from_slice(v);
        }
        controls[16] = [
            self.history.is_some() as u8 as f32,
            self.feather,
            (self.local != [[0.; 2]; N]) as u8 as f32,
            0.,
        ];
        controls
    }

    fn deform(&self, z: [f32; 2]) -> [f32; 2] {
        let gain = (8. * (0.5 - z[0].abs().max(z[1].abs()))).clamp(0., 1.);
        if gain == 0. {
            return z;
        }
        let [x, y] = z.map(|v| (v + 0.5) * 3.);
        let i = (x as usize).min(2);
        let j = (y as usize).min(2);
        let a = i + 4 * j;
        std::array::from_fn(|k| {
            let row = |n: usize| {
                self.local[n][k] + (self.local[n + 1][k] - self.local[n][k]) * (x - i as f32)
            };
            z[k] + gain * (row(a) + (row(a + 4) - row(a)) * (y - j as f32))
        })
    }

    fn sample(
        &self,
        primary: AuxiliaryFloatFrame<'_>,
        history: Option<AuxiliaryFloatFrame<'_>>,
        position: [f32; 2],
        size: [f32; 2],
        local: bool,
    ) -> Option<[f32; 4]> {
        let z = project(self.current, position)?;
        let p = scan::observe(if local { self.deform(z) } else { z }, self.current.scan)?;
        let color = |raster, coords: [f32; 2]| {
            crate::auxiliary::sample_auxiliary_color_f32(
                raster,
                coords.map(|v| v + 0.5),
                AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
                false,
            )
        };
        if inside(p) {
            return Some(color(primary, p));
        }
        let (_, warp) = self.history?;
        let uv = scan::observe(project(warp, z)?, warp.scan)?;
        if !inside(uv) {
            return None;
        }
        let image = history?;
        let [a, b, tx, c, d, ty] = image.transform;
        let [x, y] = uv.map(|v| v + 0.5);
        if !inside([a * x + b * y + tx - 0.5, c * x + d * y + ty - 0.5]) {
            return None;
        }
        let mut old = color(image, uv);
        // Feather only outside the original image. Do not replace transparent
        // foreground or create coverage unsupported by the older shot.
        let gap = ((p[0].abs() - 0.5) * size[0]).max((p[1].abs() - 0.5) * size[1]);
        if old[3] > 0. && gap < self.feather {
            let edge = color(primary, p);
            let weight = 0.5 * edge[3] * (1. - gap / self.feather);
            for k in 0..3 {
                old[k] += (edge[k] - old[k]) * weight;
            }
        }
        Some(old)
    }

    pub(crate) fn apply<E: From<EffectFloatFrameError>>(
        &self,
        primary: EffectFloatFrameView<'_>,
        history: Option<AuxiliaryFloatFrame<'_>>,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E> {
        checkpoint()?;
        let mut out = Vec::new();
        out.try_reserve_exact(primary.pixels().len()).map_err(|_| {
            EffectFloatFrameError::AllocationUnavailable {
                required_bytes: size_of_val(primary.pixels()),
            }
        })?;
        let (w, h) = (primary.extent().width(), primary.extent().height());
        let size = [w as f32, h as f32];
        let primary = AuxiliaryFloatFrame::new(primary, AuxiliaryPolicy::MATCH_PRIMARY);
        let local = self.local != [[0.; 2]; N];
        for y in 0..h {
            checkpoint()?;
            let v = (y as f32 + 0.5) / size[1] - 0.5;
            for x in 0..w {
                let u = (x as f32 + 0.5) / size[0] - 0.5;
                out.push(self.sample(primary, history, [u, v], size, local).unwrap_or([0.; 4]));
            }
        }
        Ok(out)
    }
}
