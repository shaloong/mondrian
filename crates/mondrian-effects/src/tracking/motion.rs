//! Persistent, clip-local motion evidence. The host supplies the exact source
//! schedule and an opaque identity for media interpretation. Measurements are
//! independent of replay controls, graphics devices and decoder lifetimes.

mod controls;
mod picture;
mod record;

use super::{
    camera::{CameraAnalysis, CameraRequest},
    planar::{PlanarRequest, PlanarTracks},
    reframe::{ReframeAnalysis, ReframeRequest},
    rolling::RollingMotion,
    spherical::SphericalMotion,
    trajectories::{PointTracks, MAX_TRACK_FRAMES},
    PointTrackingFrame, TrackingError,
};
use crate::EffectNode;
use mondrian_core::TimelineTime;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

pub(super) use controls::Controls;
pub use record::AnalysisRecord;

/// Only parameters that require new measurements belong here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MotionRequest {
    /// Track the reference surface onto neighboring images.
    Planar(PlanarRequest),
    Camera(CameraRequest),
    /// Select the spatial density of rolling shutter evidence.
    Rolling {
        detailed: bool,
    },
    /// Camera trajectory in the encoded equirectangular sphere.
    Spherical,
    /// Follow the subject independently of final crop and output geometry.
    Reframe(ReframeRequest),
}

impl MotionRequest {
    /// Check against the actual sample count before opening a decoder.
    pub fn validate(&self, length: usize) -> Result<(), TrackingError> {
        match self {
            Self::Planar(request) => request.validate(length),
            Self::Camera(request) => request.validate(length),
            Self::Rolling { .. } | Self::Spherical if (1..=MAX_TRACK_FRAMES).contains(&length) => {
                Ok(())
            }
            Self::Rolling { .. } | Self::Spherical => Err(invalid("invalid motion sample count")),
            Self::Reframe(request) => request.validate(length),
        }
    }
}

/// Algorithm-specific evidence. The variant is stored explicitly to reject
/// accidentally pasting a different analysis into an otherwise valid effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionAnalysis {
    /// Ordered surface poses and adjacent fit evidence.
    Planar(PlanarTracks),
    Camera(CameraAnalysis),
    /// Per-interval global and local exposure motion.
    Rolling(RollingMotion),
    /// Per-shot camera orientation, without replay constraints.
    Spherical(SphericalMotion),
    /// Encoded-raster subject positions with explicit shot boundaries.
    Reframe(ReframeAnalysis),
}

/// A motion payload plus its source, schedule and input identity.
pub type MotionRecord = AnalysisRecord<MotionAnalysis>;

/// Missing or superseded evidence is inert. Corrupt data is always an error.
pub fn effect_motion(effect: &EffectNode) -> Result<Option<MotionRecord>, TrackingError> {
    MotionRecord::from_effect(effect)
}

fn invalid(message: &str) -> TrackingError {
    TrackingError::InvalidSettings(message.to_owned())
}

mod private {
    pub trait Sealed {}
    impl Sealed for super::PointTracks {}
    impl Sealed for super::MotionAnalysis {}
}

/// A closed set of analysis outputs that can share one media capture
/// schedule. Each output supplies its own measurement and replay policy.
pub trait MotionPayload: private::Sealed + Serialize + DeserializeOwned {
    /// Controls that change the measured evidence.
    type Request: std::fmt::Debug + Clone;
    /// Stable legacy metadata key.
    const KEY: &'static str;
    /// Wire revision for this payload family.
    const REVISION: u32;
    /// Whether rendering requires the resolved source display geometry.
    const REQUIRES_PICTURE: bool;
    /// Static controls only, independent of playhead or property namespace.
    fn request_for(effect: &EffectNode) -> Result<Self::Request, TrackingError>;
    /// Reject invalid settings before loading any image.
    fn validate_request(request: &Self::Request, length: usize) -> Result<(), TrackingError>;
    /// Measurement entry independent of media or decoder type.
    fn measure<E: From<TrackingError>>(
        request: Self::Request,
        times: &[TimelineTime],
        load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, E>;
    /// The capture owns the full-source aperture. Only calibrated motion
    /// needs it during measurement; older payloads consume just the raster.
    fn measure_on_picture<E: From<TrackingError>>(
        request: Self::Request,
        times: &[TimelineTime],
        _picture: Option<mondrian_core::ResolvedPictureGeometry>,
        load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        Self::measure(request, times, load, canceled, progress)
    }
    fn validate_picture(
        &self,
        _picture: Option<mondrian_core::ResolvedPictureGeometry>,
    ) -> Result<(), TrackingError> {
        Ok(())
    }

    /// Compare controls, rejecting the wrong algorithm entirely.
    fn matches_request(&self, request: &Self::Request) -> Result<bool, TrackingError>;
    /// Cheap display hint. May only inspect the small request portion.
    fn request_hint(value: &Value, request: &Self::Request) -> bool;
    /// Number of image observations, including the reference.
    fn frame_count(&self) -> usize;
    /// Exact clock time of one observation, in chronological order.
    fn time_at(&self, index: usize) -> Option<TimelineTime>;
    /// Actual measured raster.
    fn raster(&self) -> [u32; 2];
    /// Transitive heap allocations of the algorithm-specific output.
    fn heap_bytes(&self) -> usize;
}

impl MotionPayload for MotionAnalysis {
    type Request = MotionRequest;
    const KEY: &'static str = "clip_motion_analysis";
    const REVISION: u32 = 1;
    const REQUIRES_PICTURE: bool = true;

    fn request_for(effect: &EffectNode) -> Result<Self::Request, TrackingError> {
        MotionRequest::from_effect(effect)
    }

    fn validate_request(request: &Self::Request, length: usize) -> Result<(), TrackingError> {
        request.validate(length)
    }

    fn measure<E: From<TrackingError>>(
        request: MotionRequest,
        times: &[TimelineTime],
        load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        match request {
            MotionRequest::Planar(r) => {
                PlanarTracks::analyze(r, times, load, canceled, progress).map(Self::Planar)
            }
            MotionRequest::Camera(_) => {
                Err(invalid("camera analysis requires source aperture").into())
            }
            MotionRequest::Rolling { detailed } => {
                RollingMotion::analyze(detailed, times, load, canceled, progress).map(Self::Rolling)
            }
            MotionRequest::Spherical => {
                SphericalMotion::analyze(times, load, canceled, progress).map(Self::Spherical)
            }
            MotionRequest::Reframe(r) => {
                ReframeAnalysis::analyze(r, times, load, canceled, progress).map(Self::Reframe)
            }
        }
    }

    fn measure_on_picture<E: From<TrackingError>>(
        request: MotionRequest,
        times: &[TimelineTime],
        picture: Option<mondrian_core::ResolvedPictureGeometry>,
        load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        match request {
            MotionRequest::Camera(r) => CameraAnalysis::analyze(
                r,
                picture.ok_or_else(|| invalid("camera analysis requires source aperture"))?,
                times,
                load,
                canceled,
                progress,
            )
            .map(Self::Camera),
            _ => Self::measure(request, times, load, canceled, progress),
        }
    }

    fn validate_picture(
        &self,
        picture: Option<mondrian_core::ResolvedPictureGeometry>,
    ) -> Result<(), TrackingError> {
        if let Self::Camera(camera) = self {
            camera.validate_picture(picture.ok_or_else(|| invalid("camera aperture missing"))?)?;
        }
        Ok(())
    }

    fn matches_request(&self, request: &Self::Request) -> Result<bool, TrackingError> {
        match (self, request) {
            (Self::Planar(t), MotionRequest::Planar(r)) => Ok(t.request() == r),
            (Self::Rolling(t), MotionRequest::Rolling { detailed }) => {
                Ok(t.detailed() == *detailed)
            }
            (Self::Spherical(_), MotionRequest::Spherical) => Ok(true),
            (Self::Camera(t), MotionRequest::Camera(r)) => Ok(t.request() == r),
            (Self::Reframe(t), MotionRequest::Reframe(r)) => Ok(t.request() == r),
            _ => Err(invalid("motion record does not belong to this effect")),
        }
    }

    fn request_hint(value: &Value, request: &Self::Request) -> bool {
        match request {
            MotionRequest::Planar(r) => {
                value
                    .get("planar")
                    .and_then(|v| v.get("request"))
                    .and_then(|v| PlanarRequest::deserialize(v).ok())
                    .as_ref()
                    == Some(r)
            }
            MotionRequest::Rolling { detailed } => {
                value.get("rolling").and_then(|v| v.get("detailed")).and_then(Value::as_bool)
                    == Some(*detailed)
            }
            MotionRequest::Camera(r) => {
                value
                    .get("camera")
                    .and_then(|v| v.get("request"))
                    .and_then(|v| CameraRequest::deserialize(v).ok())
                    .as_ref()
                    == Some(r)
            }
            MotionRequest::Spherical => {
                value.get("spherical").and_then(|s| s.get("times")).is_some_and(Value::is_array)
            }
            MotionRequest::Reframe(r) => {
                value
                    .get("reframe")
                    .and_then(|v| v.get("request"))
                    .and_then(|v| ReframeRequest::deserialize(v).ok())
                    .as_ref()
                    == Some(r)
            }
        }
    }

    fn frame_count(&self) -> usize {
        match self {
            Self::Planar(t) => t.samples().len(),
            Self::Rolling(t) => t.times().len(),
            Self::Spherical(t) => t.times().len(),
            Self::Camera(t) => t.frames().len(),
            Self::Reframe(t) => t.samples().len(),
        }
    }

    fn time_at(&self, index: usize) -> Option<TimelineTime> {
        match self {
            Self::Planar(t) => t.samples().get(index).map(|row| row.time),
            Self::Rolling(t) => t.times().get(index).copied(),
            Self::Spherical(t) => t.times().get(index).copied(),
            Self::Camera(t) => t.frames().get(index).map(|f| f.time()),
            Self::Reframe(t) => t.samples().get(index).map(|row| row.time),
        }
    }

    fn raster(&self) -> [u32; 2] {
        match self {
            Self::Planar(t) => t.raster(),
            Self::Rolling(t) => t.raster(),
            Self::Spherical(t) => t.raster(),
            Self::Camera(t) => t.raster(),
            Self::Reframe(t) => t.raster(),
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Planar(t) => t.retained_bytes_estimate().saturating_sub(std::mem::size_of_val(t)),
            Self::Rolling(t) => t.retained_bytes(),
            Self::Spherical(t) => t.retained_bytes(),
            Self::Camera(t) => t.heap_bytes(),
            Self::Reframe(t) => std::mem::size_of_val(t.samples()),
        }
    }
}
#[cfg(test)]
mod tests;
