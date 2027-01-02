//! Ordered observations and reference-relative motion for independent points.
//! Normalized image positions are converted to physical pixels only for fitting.

mod storage;
pub use super::bounds::{MAX_TRACK_FRAMES, MAX_TRACK_RASTER_DIMENSION};
pub use storage::{effect_tracks, PointTrackAnalysis};

use super::{
    bounds::{self, MAX_POINTS},
    points::select_for_motion,
    track_points, PointMatch, PointTrackingFrame, PointTrackingSettings, TrackingError,
};
use mondrian_core::TimelineTime;
use serde::{Deserialize, Serialize};

/// Initialization at the reference image. The array order is the stable point identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PointSeeds {
    /// Select spatially separated features in the chosen matching channels.
    Automatic(u8),
    /// Normalized pixel-center positions, in the original picture's orientation.
    Positions(#[serde(deserialize_with = "bounds::points")] Box<[[f32; 2]]>),
}

/// Controls that affect measured observations. Presentation and smoothing are independent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackRequest {
    /// Index in the ordered, half-open clip sample set.
    pub reference: usize,
    /// Feature selection.
    pub seeds: PointSeeds,
    /// Search distance in analysis pixels and matching channel selection.
    pub matching: PointTrackingSettings,
}

fn invalid(reason: &str) -> TrackingError {
    TrackingError::InvalidSettings(reason.to_owned())
}

fn positions_valid(points: &[[f32; 2]]) -> bool {
    points
        .iter()
        .enumerate()
        .all(|(i, p)| p.iter().all(|v| (0.0..=1.0).contains(v)) && !points[..i].contains(p))
}

impl TrackRequest {
    /// Reject invalid author data before the first frame is decoded.
    pub fn validate(&self, length: usize) -> Result<(), TrackingError> {
        if self.reference >= length || length > MAX_TRACK_FRAMES {
            return Err(invalid("invalid reference frame or sample count"));
        }
        self.matching.validate()?;
        match &self.seeds {
            PointSeeds::Automatic(n) if (1..=MAX_POINTS).contains(&usize::from(*n)) => Ok(()),
            PointSeeds::Positions(p)
                if (1..=MAX_POINTS).contains(&p.len()) && positions_valid(p) =>
            {
                Ok(())
            }
            _ => Err(invalid("expected one to ten distinct, normalized seeds")),
        }
    }
}

/// Exactly one observation per original point, including all losses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointSample {
    /// Exact clip-local author time.
    pub time: TimelineTime,
    /// Original point order. Lost points stay lost in this direction.
    #[serde(deserialize_with = "bounds::points")]
    pub observations: Box<[PointMatch]>,
}

fn measured(observation: PointMatch) -> Option<[f32; 2]> {
    match observation {
        PointMatch::Tracked { position, .. } => Some(position),
        PointMatch::Lost(_) => None,
    }
}

pub(super) fn advance(
    previous: &PointTrackingFrame,
    next: &PointTrackingFrame,
    prior: &[PointMatch],
    matching: PointTrackingSettings,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Box<[PointMatch]>, TrackingError> {
    if previous.width() != next.width() || previous.height() != next.height() {
        return Err(TrackingError::FrameExtentMismatch);
    }
    let active: Vec<_> = prior.iter().copied().filter_map(measured).collect();
    let mut result = prior.to_vec();
    if !active.is_empty() {
        let matches = track_points(previous, next, &active, matching, canceled)?;
        for (slot, value) in result.iter_mut().filter(|m| measured(**m).is_some()).zip(matches) {
            *slot = value;
        }
    }
    Ok(result.into_boxed_slice())
}

/// A checked tracking run. A point may only disappear when moving away from the reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TrackWire")]
pub struct PointTracks {
    request: TrackRequest,
    raster: [u32; 2],
    samples: Box<[PointSample]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackWire {
    request: TrackRequest,
    raster: [u32; 2],
    #[serde(deserialize_with = "bounds::frames")]
    samples: Box<[PointSample]>,
}

impl TryFrom<TrackWire> for PointTracks {
    type Error = TrackingError;
    fn try_from(wire: TrackWire) -> Result<Self, Self::Error> {
        let TrackWire { request, raster, samples } = wire;
        request.validate(samples.len())?;
        if !bounds::valid_raster(raster) || samples.windows(2).any(|s| s[0].time >= s[1].time) {
            return Err(invalid("invalid tracking raster or sample order"));
        }
        let start = request.reference;
        let seeds: Vec<_> =
            samples[start].observations.iter().copied().filter_map(measured).collect();
        let matches = match &request.seeds {
            PointSeeds::Automatic(count) => seeds.len() == usize::from(*count),
            PointSeeds::Positions(positions) => positions.as_ref() == seeds,
        };
        if !matches || !positions_valid(&seeds) {
            return Err(invalid("invalid point reference observations"));
        }
        for (index, sample) in samples.iter().enumerate() {
            if sample.observations.len() != seeds.len() {
                return Err(invalid("point count changed during tracking"));
            }
            for &value in &sample.observations {
                if let PointMatch::Tracked { position, confidence, round_trip_error_px } = value
                    && (!position.iter().all(|v| (0.0..=1.0).contains(v))
                        || !(0.0..=1.0).contains(&confidence)
                        || !round_trip_error_px.is_finite()
                        || round_trip_error_px < 0.0
                        || (index == start && (confidence != 1.0 || round_trip_error_px != 0.0)))
                {
                    return Err(invalid("invalid point measurement"));
                }
            }
        }
        // All row lengths have been validated before indexing a neighbor.
        for (i, row) in samples.iter().enumerate() {
            if i == start {
                continue;
            }
            let neighbor = &samples[if i < start { i + 1 } else { i - 1 }];
            if row
                .observations
                .iter()
                .zip(&neighbor.observations)
                .any(|(new, old)| matches!(old, PointMatch::Lost(_)) && old != new)
            {
                return Err(invalid("point identity changed after loss"));
            }
        }
        Ok(Self { request, raster, samples })
    }
}

impl PointTracks {
    pub(super) fn camera_batch(
        raster: [u32; 2],
        matching: PointTrackingSettings,
        rows: Vec<PointSample>,
    ) -> Result<Self, TrackingError> {
        let count = rows.first().ok_or_else(|| invalid("empty camera batch"))?.observations.len();
        let request = TrackRequest {
            reference: 0,
            seeds: PointSeeds::Automatic(count as u8),
            matching,
        };
        TrackWire { request, raster, samples: rows.into_boxed_slice() }.try_into()
    }
    /// Freeze the reference once, then walk in both directions with a rolling image pair.
    /// Decode failures and cancellation propagate without publishing a partial record.
    pub fn analyze<E: From<TrackingError>>(
        request: TrackRequest,
        times: &[TimelineTime],
        mut decode: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        request.validate(times.len())?;
        if times.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid("unordered point sample times").into());
        }
        if canceled() {
            return Err(TrackingError::Canceled.into());
        }
        let index = request.reference;
        let origin = decode(index)?;
        let raster = [origin.width(), origin.height()];
        if !bounds::valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent.into());
        }
        let seeds = match &request.seeds {
            PointSeeds::Automatic(count) => select_for_motion(
                &origin,
                usize::from(*count),
                request.matching,
                &mut canceled,
            )?,
            PointSeeds::Positions(p) => p.to_vec(),
        };
        let reference = PointSample {
            time: times[index],
            observations: seeds
                .into_iter()
                .map(|position| PointMatch::Tracked {
                    position,
                    confidence: 1.,
                    round_trip_error_px: 0.,
                })
                .collect(),
        };
        let mut samples = Vec::with_capacity(times.len());
        samples.push(reference);
        progress(1, times.len());
        for forward in [false, true] {
            let mut previous = None;
            let steps = if forward {
                times.len() - index - 1
            } else {
                index
            };
            for distance in 1..=steps {
                if canceled() {
                    return Err(TrackingError::Canceled.into());
                }
                let i = if forward {
                    index + distance
                } else {
                    index - distance
                };
                let prior = &samples.last().expect("reference observation").observations;
                let observations = if prior.iter().any(|p| measured(*p).is_some()) {
                    let image = decode(i)?;
                    let observations = advance(
                        previous.as_ref().unwrap_or(&origin),
                        &image,
                        prior,
                        request.matching,
                        &mut canceled,
                    )?;
                    previous = Some(image);
                    observations
                } else {
                    prior.clone()
                };
                samples.push(PointSample { time: times[i], observations });
                progress(samples.len(), times.len());
            }
            if !forward {
                samples.reverse();
            }
        }
        if canceled() {
            return Err(TrackingError::Canceled.into());
        }
        Ok(TrackWire {
            request,
            raster,
            samples: samples.into_boxed_slice(),
        }
        .try_into()?)
    }

    /// The original tracking configuration.
    pub fn request(&self) -> &TrackRequest {
        &self.request
    }

    /// Exact analysis raster, before pixel-aspect compensation.
    pub fn raster(&self) -> [u32; 2] {
        self.raster
    }

    /// Chronological observations, independent of decode order.
    pub fn samples(&self) -> &[PointSample] {
        &self.samples
    }

    /// Fit a line in true sample time using a triangular window in sample order.
    /// Missing observations are never interpolated or extrapolated.
    pub fn smoothed_position(&self, frame: usize, point: usize, radius: u8) -> Option<[f64; 2]> {
        let sample = self.samples.get(frame)?;
        let value = measured(*sample.observations.get(point)?)?.map(f64::from);
        if radius > 100 {
            return None;
        }
        if radius == 0 {
            return Some(value);
        }
        let radius = usize::from(radius);
        let mut sums = [0.; 3];
        let mut ys = [[0.; 2]; 2];
        let start = frame.saturating_sub(radius);
        let end = (frame + radius + 1).min(self.samples.len());
        for (i, row) in self.samples[start..end].iter().enumerate() {
            let PointMatch::Tracked { position, confidence, .. } = row.observations[point] else {
                continue;
            };
            let t = row.time.distance_from_f64(sample.time);
            let weight = (radius + 1 - (start + i).abs_diff(frame)) as f64 * f64::from(confidence);
            sums[0] += weight;
            sums[1] += weight * t;
            sums[2] += weight * t * t;
            for (y, v) in ys.iter_mut().zip(position) {
                y[0] += weight * f64::from(v);
                y[1] += weight * t * f64::from(v);
            }
        }
        let [w, x, xx] = sums;
        let det = w * xx - x * x;
        if det <= f64::EPSILON * w * xx {
            return Some(value);
        }
        Some(ys.map(|[y, xy]| (y * xx - x * xy) / det))
    }

    /// Sample one trajectory at a precise clip time. An exact hit only needs
    /// that observation. Between frames both measurements must be present.
    pub fn position_at(&self, time: TimelineTime, point: usize, radius: u8) -> Option<[f64; 2]> {
        match self.samples.binary_search_by_key(&time, |s| s.time) {
            Ok(index) => self.smoothed_position(index, point, radius),
            Err(right) => {
                let left = right.checked_sub(1)?;
                let a = self.smoothed_position(left, point, radius)?;
                let b = self.smoothed_position(right, point, radius)?;
                let start = self.samples[left].time;
                let t = time.distance_from_f64(start)
                    / self.samples[right].time.distance_from_f64(start);
                Some(std::array::from_fn(|axis| {
                    a[axis] + t * (b[axis] - a[axis])
                }))
            }
        }
    }

    /// Fit motion relative to the reference in square pixels. Supply the display
    /// aspect of the full source image, including any non-square pixels.
    /// Return no solution on loss or when the surviving points disagree.
    pub fn motion(&self, frame: usize, display_aspect: f64, radius: u8) -> Option<PointMotion> {
        self.motion_at(self.samples.get(frame)?.time, display_aspect, radius)
    }

    /// Use only points with continuous evidence at the requested time.
    pub fn motion_at(
        &self,
        time: TimelineTime,
        display_aspect: f64,
        radius: u8,
    ) -> Option<PointMotion> {
        if !display_aspect.is_finite() || display_aspect <= 0. || radius > 100 {
            return None;
        }
        let height = f64::from(self.raster[1]);
        let width = height * display_aspect;
        if !width.is_finite() {
            return None;
        }
        let physical = |[x, y]: [f64; 2]| glam::DVec2::new(x * width, y * height);
        let total = self.samples[self.request.reference].observations.len();
        let pairs: Vec<_> = (0..total)
            .filter_map(|point| {
                let from =
                    physical(self.smoothed_position(self.request.reference, point, radius)?);
                let to = physical(self.position_at(time, point, radius)?);
                Some((from, to))
            })
            .collect();
        if total == 1 {
            let &(from, to) = pairs.first()?;
            return Some(PointMotion {
                translation: (to - from).to_array(),
                scale: 1.,
                angle: 0.,
                support: 1,
            });
        }
        fit_consensus(&pairs)
    }
}

/// Orientation-preserving similarity, acting about the top left of the image.
/// Scale the reference, rotate in image coordinates, then add the translation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointMotion {
    /// In physical analysis pixels, with one vertical pixel as the unit.
    pub translation: [f64; 2],
    /// Ratio of fitted to reference length.
    pub scale: f64,
    /// Clockwise rotation in radians, in the interval [-π,π].
    pub angle: f64,
    /// Number of measured points that agree with this motion.
    pub support: usize,
}

type Pair = (glam::DVec2, glam::DVec2);

fn fit_consensus(pairs: &[Pair]) -> Option<PointMotion> {
    use glam::DVec2;
    const TOLERANCE_SQUARED: f64 = 2.5 * 2.5;
    let mut best = (0, f64::INFINITY, 0u16);
    // Two observations define a similarity exactly, so any pair can tie
    // when a third point disagrees. Do not choose an arbitrary pair.
    for (i, &(a, b)) in pairs.iter().enumerate() {
        for &(c, d) in &pairs[i + 1..] {
            let x = c - a;
            let y = d - b;
            let length = x.length_squared();
            if length < 1.0 || y.length_squared() < 1e-8 {
                continue;
            }
            let factor = DVec2::new(x.dot(y), x.perp_dot(y)) / length;
            let mut mask = 0u16;
            let mut error = 0.;
            for (index, &(p, q)) in pairs.iter().enumerate() {
                let delta = (b + factor.rotate(p - a)).distance_squared(q);
                if delta <= TOLERANCE_SQUARED {
                    mask |= 1 << index;
                    error += delta;
                }
            }
            let n = mask.count_ones() as usize;
            if n > best.0 || (n == best.0 && error < best.1) {
                best = (n, error, mask);
            }
        }
    }
    let (support, _, mask) = best;
    if support < 2 || (support == 2 && pairs.len() > 2) || support * 2 <= pairs.len() {
        return None;
    }
    let inliers = pairs
        .iter()
        .enumerate()
        .filter_map(|(i, pair)| (mask & (1 << i) != 0).then_some(*pair));
    let (a, b) = inliers
        .clone()
        .fold((DVec2::ZERO, DVec2::ZERO), |(a, b), (p, q)| (a + p, b + q));
    let (a, b) = (a / support as f64, b / support as f64);
    let mut sum = DVec2::ZERO;
    let mut norm = 0.;
    for (p, q) in inliers {
        let x = p - a;
        let y = q - b;
        sum += DVec2::new(x.dot(y), x.perp_dot(y));
        norm += x.length_squared();
    }
    let factor = sum / norm;
    let scale = factor.length();
    let translation = b - factor.rotate(a);
    if !scale.is_finite() || scale <= 1e-8 || !translation.is_finite() {
        return None;
    }
    Some(PointMotion {
        translation: translation.to_array(),
        scale,
        angle: factor.y.atan2(factor.x),
        support,
    })
}

#[cfg(test)]
mod tests;
