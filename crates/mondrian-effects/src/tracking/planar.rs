//! Registered motion of a four-corner surface on a clip-local sample grid.
//! Decoder, source identity and author transactions belong to the caller.

mod estimate;
mod geometry;
mod mesh;
#[cfg(test)]
mod tests;

use super::{
    bounds::{self, MAX_TRACK_FRAMES},
    PointTrackingFrame, TrackingError, TrackingQuality,
};
pub use geometry::PlanarPose;
use mondrian_core::TimelineTime;
use serde::{Deserialize, Serialize};

/// Degrees of freedom retained by the surface motion model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanarMode {
    /// Robust two-axis displacement of the surface.
    Point,
    /// A single projective transformation per step.
    Plane,
    /// Projective motion and locally fitted residuals on a 3 × 3 lattice.
    Mesh,
}

/// Inputs that affect measured motion. Smoothing is a replay decision.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanarRequest {
    /// Number of motion degrees of freedom.
    pub mode: PlanarMode,
    /// Zero-based index of the original surface.
    pub reference: usize,
    /// Feature and search budget in 0..=100.
    pub precision: f32,
    /// Percentage change in feature region size around the surface center.
    pub expansion: f32,
    /// Normalized raster corners in TL, TR, BR, BL order.
    pub corners: [[f32; 2]; 4],
}

impl Default for PlanarRequest {
    fn default() -> Self {
        Self {
            mode: PlanarMode::Plane,
            reference: 0,
            precision: 50.,
            expansion: 5.,
            corners: [[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
        }
    }
}

fn invalid(message: &str) -> TrackingError {
    TrackingError::InvalidSettings(message.into())
}

impl PlanarRequest {
    fn search_radius(&self) -> u16 {
        12 + (self.precision * 0.28).round() as u16
    }

    /// Check resource and geometry limits before requesting any decode.
    pub fn validate(&self, length: usize) -> Result<(), TrackingError> {
        if self.reference >= length
            || length > MAX_TRACK_FRAMES
            || !(0.0..=100.0).contains(&self.precision)
            || !(-50.0..=50.0).contains(&self.expansion)
        {
            return Err(invalid("invalid planar request or sample count"));
        }
        if !self.corners.iter().flatten().all(|x| (0.0..=1.0).contains(x)) {
            return Err(TrackingError::InvalidRegion);
        }
        PlanarPose::projective(self.corners)?;
        Ok(())
    }
}

/// One absolute pose, with pairwise evidence relative to its neighbor
/// closer to the reference. Only the reference has no quality field.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanarSample {
    /// Exact clip-local sample time.
    pub time: TimelineTime,
    /// Surface on this sample.
    pub pose: PlanarPose,
    /// Measurements supporting this step.
    pub quality: Option<TrackingQuality>,
}

/// Validated, strictly ordered analysis. Deserialization uses the same
/// evidence checks as publication of a fresh analysis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "PlanarWire")]
pub struct PlanarTracks(PlanarWire);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanarWire {
    request: PlanarRequest,
    raster: [u32; 2],
    #[serde(deserialize_with = "bounds::frames")]
    samples: Box<[PlanarSample]>,
}

impl TryFrom<PlanarWire> for PlanarTracks {
    type Error = TrackingError;
    fn try_from(wire: PlanarWire) -> Result<Self, TrackingError> {
        let rows = &wire.samples;
        let request = wire.request;
        request.validate(rows.len())?;
        if !bounds::valid_raster(wire.raster) {
            return Err(TrackingError::InvalidFrameExtent);
        }
        let origin = PlanarPose::projective(request.corners)?;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && row.time <= rows[i - 1].time {
                return Err(invalid("unordered planar samples"));
            }
            if i == request.reference {
                if row.quality.is_some() || row.pose != origin {
                    return Err(invalid("inconsistent planar reference"));
                }
            } else {
                let quality = row.quality.ok_or(TrackingError::LowConfidence)?;
                estimate::validate_quality(&request, quality)?;
                let neighbor = if i < request.reference { i + 1 } else { i - 1 };
                row.pose.validate_step(&request, origin, rows[neighbor].pose, wire.raster)?;
            }
        }
        Ok(Self(wire))
    }
}

fn check(canceled: &mut impl FnMut() -> bool) -> Result<(), TrackingError> {
    if canceled() {
        Err(TrackingError::Canceled)
    } else {
        Ok(())
    }
}

impl PlanarTracks {
    /// Decode each sample once, always beginning at the reference. Failures
    /// discard the entire result. The two directions share no incremental fit.
    pub fn analyze<E: From<TrackingError>>(
        request: PlanarRequest,
        times: &[TimelineTime],
        mut load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        request.validate(times.len())?;
        if times.windows(2).any(|w| w[0] >= w[1]) {
            return Err(invalid("unordered planar sample times").into());
        }
        let index = request.reference;
        check(&mut canceled)?;
        let reference = load(index)?;
        let raster = [reference.width(), reference.height()];
        if !bounds::valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent.into());
        }
        let origin = PlanarPose::projective(request.corners)?;
        let seeds = estimate::features(&reference, origin, &request, &mut canceled)?;
        let working_space = reference.working_space();
        let mut anchor = Some((reference, seeds));
        let mut rows = Vec::with_capacity(times.len());
        rows.push(PlanarSample { time: times[index], pose: origin, quality: None });
        progress(1, times.len());
        for forward in [false, true] {
            let mut previous = None;
            let mut pose = origin;
            let count = if forward {
                times.len() - 1 - index
            } else {
                index
            };
            for step in 1..=count {
                check(&mut canceled)?;
                let i = if forward { index + step } else { index - step };
                let frame = load(i)?;
                if [frame.width(), frame.height()] != raster {
                    return Err(TrackingError::FrameExtentMismatch.into());
                }
                if frame.working_space() != working_space {
                    return Err(invalid("planar sample working space changed").into());
                }
                let (next, quality) = if let Some(prior) = previous.as_ref() {
                    estimate::features(prior, pose, &request, &mut canceled)?.advance(
                        prior,
                        &frame,
                        pose,
                        &request,
                        &mut canceled,
                    )?
                } else {
                    let (reference, seeds) =
                        anchor.as_ref().expect("first step uses the reference");
                    let result = seeds.advance(reference, &frame, pose, &request, &mut canceled)?;
                    // A middle reference survives the backward walk. The last
                    // direction releases it immediately after its first step.
                    if forward || index + 1 == times.len() {
                        anchor = None;
                    }
                    result
                };
                next.validate_step(&request, origin, pose, raster)?;
                pose = next;
                rows.push(PlanarSample { time: times[i], pose, quality: Some(quality) });
                previous = Some(frame);
                progress(rows.len(), times.len());
            }
            if !forward {
                rows.reverse();
            }
        }
        check(&mut canceled)?;
        let tracks =
            Self::try_from(PlanarWire { request, raster, samples: rows.into_boxed_slice() })?;
        check(&mut canceled)?;
        Ok(tracks)
    }

    /// Immutable controls used for measurement.
    pub const fn request(&self) -> &PlanarRequest {
        &self.0.request
    }
    /// Width and height of the actual tracking raster.
    pub const fn raster(&self) -> [u32; 2] {
        self.0.raster
    }
    /// Chronological measurements.
    pub fn samples(&self) -> &[PlanarSample] {
        &self.0.samples
    }
    /// Inline data and owned sample storage, excluding external owner overhead.
    pub fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(self.samples())
    }

    /// Smooth each absolute trajectory with a triangular sample kernel.
    /// Rebase the result so the original attachment does not move.
    pub fn pose(&self, index: usize, smoothing: f32) -> Result<PlanarPose, TrackingError> {
        let rows = self.samples();
        if index >= rows.len() || !(0.0..=100.0).contains(&smoothing) {
            return Err(invalid("invalid planar index or smoothing radius"));
        }
        let reference = self.request().reference;
        if smoothing == 0. || index == reference {
            return Ok(rows[index].pose);
        }
        let smooth = |at: usize| {
            let radius = smoothing.ceil() as usize;
            let mut sum = [[0.0f64; 2]; 9];
            let mut total = 0.;
            let first = at.saturating_sub(radius);
            for (offset, row) in rows[first..=(at + radius).min(rows.len() - 1)].iter().enumerate()
            {
                let weight =
                    (1. + f64::from(smoothing) - (first + offset).abs_diff(at) as f64).max(0.);
                total += weight;
                for (dst, src) in sum.iter_mut().zip(row.pose.nodes()) {
                    for axis in 0..2 {
                        dst[axis] += f64::from(src[axis]) * weight;
                    }
                }
            }
            sum.map(|p| p.map(|v| v / total))
        };
        let current = smooth(index);
        let anchor = smooth(reference);
        let origin = rows[reference].pose;
        PlanarPose::replay(
            self.request().mode,
            origin,
            std::array::from_fn(|i| {
                std::array::from_fn(|j| {
                    (current[i][j] - anchor[i][j] + f64::from(origin.nodes()[i][j])) as f32
                })
            }),
        )
    }

    /// Interpolate between observations. Hold endpoints; the owning clip
    /// checks its exclusive out point before invoking this method.
    pub fn pose_at(&self, time: TimelineTime, smoothing: f32) -> Result<PlanarPose, TrackingError> {
        let rows = self.samples();
        let i = match rows.binary_search_by_key(&time, |row| row.time) {
            Ok(i) => return self.pose(i, smoothing),
            Err(0) => return self.pose(0, smoothing),
            Err(i) if i == rows.len() => return self.pose(i - 1, smoothing),
            Err(i) => i,
        };
        // Form exact cross products before narrowing, even at a large
        // absolute timeline offset where f64 timestamps would coincide.
        let start = rows[i - 1].time;
        let delta = |time: TimelineTime| {
            let num = i128::from(time.numerator()) * i128::from(start.denominator())
                - i128::from(start.numerator()) * i128::from(time.denominator());
            num as f64 / time.denominator() as f64
        };
        let t = delta(time) / delta(rows[i].time);
        let a = self.pose(i - 1, smoothing)?;
        let b = self.pose(i, smoothing)?;
        PlanarPose::replay(
            self.request().mode,
            rows[self.request().reference].pose,
            std::array::from_fn(|i| {
                std::array::from_fn(|j| {
                    (f64::from(a.nodes()[i][j]) * (1. - t) + f64::from(b.nodes()[i][j]) * t) as f32
                })
            }),
        )
    }
}
