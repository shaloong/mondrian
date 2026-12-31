//! Relative camera orientation for monoscopic equirectangular footage.
//! A measured interval maps bearings from the earlier frame into the later
//! frame. Missing intervals break both integration and smoothing.
mod fit;
mod measure;
mod playback;
#[cfg(test)]
mod tests;

use super::{
    bounds::{self, MAX_TRACK_FRAMES},
    proxy::check,
    PointTrackingFrame, TrackingError,
};
use glam::DQuat;
use mondrian_core::TimelineTime;
use serde::{Deserialize, Serialize};

const SECTORS: usize = 12;
const BANDS: usize = 4;
const MIN_SUPPORT: usize = 6;
const MAX_RMS: f64 = 0.06;
const MAX_ROTATION: f64 = 0.6;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SphericalDirection {
    #[default]
    All,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphericalSettings {
    pub direction: SphericalDirection,
    /// Temporal smoothing in percent. Zero follows the input exactly.
    pub smoothing: f32,
    /// Keep the initial shot's up direction vertical in the output.
    pub keep_level: bool,
}

impl Default for SphericalSettings {
    fn default() -> Self {
        Self {
            direction: SphericalDirection::All,
            smoothing: 50.,
            keep_level: true,
        }
    }
}

/// Quality and orientation of one measured interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SphericalEvidence {
    Cut,
    Insufficient,
    Measured {
        /// Unit quaternion in xyzw order with nonnegative real part.
        rotation: [f32; 4],
        support: u8,
        matched: u8,
        rms_radians: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Knot {
    /// From the initial bearing of this continuous shot to the current bearing.
    pose: DQuat,
    first: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "MotionWire")]
pub struct SphericalMotion {
    raster: [u32; 2],
    times: Box<[TimelineTime]>,
    segments: Box<[SphericalEvidence]>,
    #[serde(skip)]
    path: Box<[Knot]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MotionWire {
    raster: [u32; 2],
    #[serde(deserialize_with = "bounds::frames")]
    times: Box<[TimelineTime]>,
    #[serde(deserialize_with = "bounds::segments")]
    segments: Box<[SphericalEvidence]>,
}

fn invalid(message: &str) -> TrackingError {
    TrackingError::InvalidSettings(message.to_owned())
}

fn validate_times(times: &[TimelineTime]) -> Result<(), TrackingError> {
    if times.is_empty()
        || times.len() > MAX_TRACK_FRAMES
        || times.windows(2).any(|pair| pair[1] <= pair[0])
    {
        return Err(invalid(
            "expected strictly increasing spherical sample times",
        ));
    }
    Ok(())
}

impl TryFrom<MotionWire> for SphericalMotion {
    type Error = TrackingError;

    fn try_from(wire: MotionWire) -> Result<Self, Self::Error> {
        let MotionWire { raster, times, segments } = wire;
        validate_times(&times)?;
        if !bounds::valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent);
        }
        if segments.len() + 1 != times.len() {
            return Err(invalid("invalid spherical interval count"));
        }
        let mut path = Vec::with_capacity(times.len());
        let mut knot = Knot { pose: DQuat::IDENTITY, first: 0 };
        path.push(knot);
        for (i, &segment) in segments.iter().enumerate() {
            knot = match segment {
                SphericalEvidence::Cut | SphericalEvidence::Insufficient => {
                    Knot { pose: DQuat::IDENTITY, first: i + 1 }
                }
                SphericalEvidence::Measured { rotation, support, matched, rms_radians } => {
                    let q = DQuat::from_array(rotation.map(f64::from));
                    if !q.is_finite()
                        || (q.length_squared() - 1.).abs() > 1e-5
                        || q.w < (MAX_ROTATION * 0.5).cos() - 1e-6
                        || usize::from(support) < MIN_SUPPORT
                        || support > matched
                        || 2 * usize::from(support) <= usize::from(matched)
                        || usize::from(matched) > SECTORS * BANDS
                        || !(0.0..=MAX_RMS as f32).contains(&rms_radians)
                    {
                        return Err(invalid("invalid spherical rotation evidence"));
                    }
                    Knot {
                        pose: (q * knot.pose).normalize(),
                        first: knot.first,
                    }
                }
            };
            path.push(knot);
        }
        Ok(Self {
            raster,
            times,
            segments,
            path: path.into_boxed_slice(),
        })
    }
}

impl SphericalMotion {
    /// Decode each sample once, retaining only the two neighboring proxies.
    pub fn analyze<E: From<TrackingError>>(
        times: &[TimelineTime],
        mut load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        validate_times(times)?;
        check(&mut canceled)?;
        let first = load(0)?;
        let raster = [first.width(), first.height()];
        if !bounds::valid_raster(raster) {
            return Err(TrackingError::InvalidFrameExtent.into());
        }
        let space = first.working_space();
        let mut previous = measure::Panorama::new(first, &mut canceled)?;
        let mut segments = Vec::with_capacity(times.len() - 1);
        progress(1, times.len());
        for i in 1..times.len() {
            check(&mut canceled)?;
            let frame = load(i)?;
            if [frame.width(), frame.height()] != raster {
                return Err(TrackingError::FrameExtentMismatch.into());
            }
            if frame.working_space() != space {
                return Err(invalid("spherical frames changed working space").into());
            }
            let next = measure::Panorama::new(frame, &mut canceled)?;
            segments.push(previous.measure(&next, &mut canceled)?);
            previous = next;
            progress(i + 1, times.len());
        }
        check(&mut canceled)?;
        let result = Self::try_from(MotionWire {
            raster,
            times: times.into(),
            segments: segments.into_boxed_slice(),
        })?;
        check(&mut canceled)?;
        Ok(result)
    }

    pub fn raster(&self) -> [u32; 2] {
        self.raster
    }

    pub fn times(&self) -> &[TimelineTime] {
        &self.times
    }

    pub fn evidence(&self, index: usize) -> Option<SphericalEvidence> {
        self.segments.get(index).copied()
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.times)
            + std::mem::size_of_val(&*self.segments)
            + std::mem::size_of_val(&*self.path)
    }
}
