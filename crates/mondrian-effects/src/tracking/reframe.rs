//! Shot-aware subject selection over a bounded sequence of working RGB frames.
//!
//! Measurements retain the original encoded axes. A separate layout evaluator
//! maps those observations into display space so changing aspect or smoothing
//! never needs another pass over the media.
use super::{
    bounds::{self, valid_raster, MAX_TRACK_FRAMES},
    PointTrackingFrame, TrackingError,
};
use mondrian_core::{TimelineTime, WorkingColorSpace};
use serde::{Deserialize, Serialize};

mod features;
mod follow;
mod layout;
#[cfg(test)]
mod tests;

pub use layout::{ReframeAspect, ReframeCrop, ReframeLayout};

/// Which kind of evidence to favor when subjects compete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReframePreference {
    /// Favor prominent, persistent figures, including stationary subjects.
    #[default]
    Subject,
    /// Favor local motion after compensating for camera translation.
    Action,
}

/// Parameters that require a new measurement pass.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReframeRequest {
    /// Zero-based sample from which to follow the subject in both directions.
    pub reference: usize,
    /// Primary selection criterion.
    pub preference: ReframePreference,
    /// Responsiveness to motion and changing subject prominence, from 0 to 100.
    pub sensitivity: f32,
}

impl Default for ReframeRequest {
    fn default() -> Self {
        Self {
            reference: 0,
            preference: ReframePreference::Subject,
            sensitivity: 50.,
        }
    }
}

impl ReframeRequest {
    /// Check all measurement controls before loading the first image.
    pub fn validate(&self, len: usize) -> Result<(), TrackingError> {
        if self.reference >= len
            || len > MAX_TRACK_FRAMES
            || !(0.0..=100.).contains(&self.sensitivity)
        {
            return Err(invalid(
                "invalid reframe sample count, reference or sensitivity",
            ));
        }
        Ok(())
    }
}

/// An observation in normalized coordinates of the complete encoded raster.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReframeSample {
    /// Exact visual author time.
    pub time: TimelineTime,
    /// The preceding sample belongs to another shot.
    pub cut_before: bool,
    /// Center of the selected region, in normalized image coordinates.
    pub center: [f32; 2],
    /// Width and height of the region, each in `[0, 1]`.
    pub extent: [f32; 2],
    /// Reliability of the observation. Zero indicates no subject evidence.
    pub confidence: f32,
}

/// A validated, chronological path independent of output geometry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Wire")]
pub struct ReframeAnalysis {
    request: ReframeRequest,
    raster: [u32; 2],
    space: WorkingColorSpace,
    samples: Box<[ReframeSample]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    request: ReframeRequest,
    raster: [u32; 2],
    space: WorkingColorSpace,
    #[serde(deserialize_with = "bounds::frames")]
    samples: Box<[ReframeSample]>,
}

fn invalid(reason: &str) -> TrackingError {
    TrackingError::InvalidSettings(reason.to_owned())
}

fn check(canceled: &mut impl FnMut() -> bool) -> Result<(), TrackingError> {
    if canceled() {
        Err(TrackingError::Canceled)
    } else {
        Ok(())
    }
}

impl TryFrom<Wire> for ReframeAnalysis {
    type Error = TrackingError;
    fn try_from(value: Wire) -> Result<Self, TrackingError> {
        let Wire { request, raster, space, samples } = value;
        request.validate(samples.len())?;
        if !valid_raster(raster)
            || samples[0].cut_before
            || samples.windows(2).any(|w| w[0].time >= w[1].time)
            || samples.iter().any(|s| {
                !(0.0..=1.).contains(&s.confidence)
                    || s.extent.iter().any(|&size| !(size > 0. && size <= 1.))
                    || s.center.into_iter().zip(s.extent).any(|(c, size)| {
                        !(0.0..=1.).contains(&c)
                            || (c - 0.5).abs() + size * 0.5 > 0.5 + f32::EPSILON
                    })
            })
        {
            return Err(invalid(
                "invalid reframe raster, chronology or subject bounds",
            ));
        }
        Ok(Self { request, raster, space, samples })
    }
}

impl ReframeAnalysis {
    /// Decode each sample once, starting at the specified reference. Only
    /// reduced feature rasters survive a decode. A cancellation, inconsistent
    /// frame or decode error rejects the complete run.
    pub fn analyze<E: From<TrackingError>>(
        request: ReframeRequest,
        times: &[TimelineTime],
        mut load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        request.validate(times.len())?;
        if times.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid("unordered reframe timestamps").into());
        }
        check(&mut canceled)?;
        let reference = request.reference;
        let first = load(reference)?;
        let raster = [first.width(), first.height()];
        if !valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent.into());
        }
        let space = first.working_space();
        let (origin, row) = features::extract(first, &mut canceled)?;
        let mut rows = Vec::with_capacity(times.len());
        rows.resize_with(times.len(), follow::Row::default);
        rows[reference] = row;
        progress(1, times.len());
        let mut completed = 1;
        for forward in [false, true] {
            let count = if forward {
                times.len() - 1 - reference
            } else {
                reference
            };
            let mut previous = None;
            let mut last = reference;
            for offset in 1..=count {
                check(&mut canceled)?;
                let i = if forward {
                    reference + offset
                } else {
                    reference - offset
                };
                let frame = load(i)?;
                if [frame.width(), frame.height()] != raster {
                    return Err(TrackingError::FrameExtentMismatch.into());
                }
                if frame.working_space() != space {
                    return Err(invalid("reframe frames must share one working color space").into());
                }
                let (image, row) = features::extract(frame, &mut canceled)?;
                rows[i] = row;
                let (left, right) = rows.split_at_mut(last.max(i));
                let before = previous.as_ref().unwrap_or(&origin);
                let (a, b) = if forward {
                    (before, &image)
                } else {
                    (&image, before)
                };
                let dt = times[last.max(i)].distance_from_f64(times[last.min(i)]);
                follow::connect(
                    a,
                    b,
                    left.last_mut().expect("adjacent samples"),
                    &mut right[0],
                    dt,
                    &mut canceled,
                )?;
                previous = Some(image);
                last = i;
                completed += 1;
                progress(completed, times.len());
            }
        }
        let samples = follow::path(&rows, times, request, &mut canceled)?;
        check(&mut canceled)?;
        Ok(Wire { request, raster, space, samples }.try_into()?)
    }

    /// Original measurement parameters.
    pub const fn request(&self) -> &ReframeRequest {
        &self.request
    }
    /// Original analysis extent in pixels.
    pub const fn raster(&self) -> [u32; 2] {
        self.raster
    }
    /// Working color space used for luminance and chroma.
    pub const fn working_space(&self) -> WorkingColorSpace {
        self.space
    }
    /// Chronological observations including explicit cut markers.
    pub fn samples(&self) -> &[ReframeSample] {
        &self.samples
    }
}
