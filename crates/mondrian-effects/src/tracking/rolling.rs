//! Rolling shutter motion evidence. One adjacent frame pair is sufficient
//! for a scan correction. Measured discontinuities never join two shots.
mod analysis;
mod projection;
#[cfg(test)]
mod tests;

use super::{
    bounds::{self, MAX_TRACK_FRAMES},
    proxy::{check, downsample},
    PointTrackingFrame, TrackingError,
};
use mondrian_core::TimelineTime;
use serde::{Deserialize, Serialize};

const LOCAL_UNITS: f64 = 131_072.;
const MAX_LOCAL: i16 = 8192;

/// Direction of increasing scan time in the original image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanDirection {
    #[default]
    TopToBottom,
    BottomToTop,
    LeftToRight,
    RightToLeft,
}

impl ScanDirection {
    /// The axis indexes normalized source coordinates, before screen cropping.
    pub(crate) fn axis_and_sign(self) -> (usize, f64) {
        match self {
            Self::TopToBottom => (1, 1.),
            Self::BottomToTop => (1, -1.),
            Self::LeftToRight => (0, 1.),
            Self::RightToLeft => (0, -1.),
        }
    }
}

/// Camera-only motion or camera motion plus a confidence-weighted flow field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollingMethod {
    #[default]
    Warp,
    PixelMotion,
}

/// Controls evaluated at output time, independent of decoded evidence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RollingSettings {
    /// Complete scan time as a percentage of the frame period.
    pub rate: f32,
    pub direction: ScanDirection,
    pub method: RollingMethod,
    /// Local field detail in percent, from 5 to 100.
    pub detail: f32,
}

impl Default for RollingSettings {
    fn default() -> Self {
        Self {
            rate: 50.,
            direction: ScanDirection::TopToBottom,
            method: RollingMethod::Warp,
            detail: 20.,
        }
    }
}

impl RollingSettings {
    pub fn validate(self) -> Result<(), TrackingError> {
        if !(0.0..=100.).contains(&self.rate) || !(5.0..=100.).contains(&self.detail) {
            Err(invalid("rolling shutter control out of range"))
        } else {
            Ok(())
        }
    }
}

/// Row-major, uniform `[0, 1]`² vertex grid including both endpoints.
/// Interpolate offsets bilinearly and add them to the output UV to sample.
#[derive(Debug, Clone, PartialEq)]
pub struct RollingMesh {
    pub size: [u32; 2],
    pub offsets: Box<[[f32; 2]]>,
}

/// Observable evidence status for a pair of consecutive author samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RollingEvidence {
    Cut,
    Insufficient,
    Measured {
        confidence: f32,
        support: u8,
        matched: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Estimate {
    // Normalized translation at image center and complex multiplier
    // minus identity in square analysis pixels.
    center: [f32; 2],
    linear: [f32; 2],
    confidence: f32,
    support: u8,
    matched: u8,
    // Residual displacement at each spatial cell, in 1/131072 of each
    // image axis. Unsupported cells have zero confidence.
    #[serde(deserialize_with = "read_local")]
    local: Box<[[i16; 3]]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Segment {
    Cut,
    Insufficient,
    Measured(Estimate),
}

/// Motion across clip-local times. No source pixels are retained.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "MotionWire")]
pub struct RollingMotion {
    detailed: bool,
    raster: [u32; 2],
    times: Box<[TimelineTime]>,
    segments: Box<[Segment]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MotionWire {
    detailed: bool,
    raster: [u32; 2],
    #[serde(deserialize_with = "bounds::frames")]
    times: Box<[TimelineTime]>,
    #[serde(deserialize_with = "bounds::segments")]
    segments: Box<[Segment]>,
}

fn invalid(message: &str) -> TrackingError {
    TrackingError::InvalidSettings(message.to_owned())
}

fn grid(detailed: bool) -> [usize; 2] {
    if detailed {
        [8, 6]
    } else {
        [5, 4]
    }
}

fn read_local<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Box<[[i16; 3]]>, D::Error> {
    let cells = |detailed| grid(detailed).into_iter().product::<usize>();
    bounds::slice(d, cells(false)..=cells(true))
}

fn validate_times(times: &[TimelineTime]) -> Result<(), TrackingError> {
    if times.is_empty()
        || times.len() > MAX_TRACK_FRAMES
        || times.windows(2).any(|pair| pair[1] <= pair[0])
    {
        return Err(invalid(
            "expected strictly increasing rolling shutter sample times",
        ));
    }
    Ok(())
}

fn validate_raster(raster: [u32; 2]) -> Result<(), TrackingError> {
    if !bounds::valid_raster(raster) {
        return Err(TrackingError::InvalidFrameExtent);
    }
    Ok(())
}

impl Estimate {
    fn valid(&self, detailed: bool, raster: [u32; 2]) -> bool {
        let [nx, ny] = grid(detailed);
        let [w, h] = raster.map(|v| v as f32);
        let [a, b] = self.linear.map(f32::abs);
        // A modest rotation in pixels may still imply an impossible flow
        // along the short axis of a panoramic raster.
        self.center.iter().all(|x| x.abs() <= 0.25)
            && a.hypot(b) <= 0.35
            && self.center[0].abs() + 0.5 * (a + b * h / w) <= 0.5
            && self.center[1].abs() + 0.5 * (a + b * w / h) <= 0.5
            && (0.0..=1.).contains(&self.confidence)
            && self.confidence > 0.
            && self.support >= 4
            && self.support <= self.matched
            && u16::from(self.support) * 2 > u16::from(self.matched)
            && usize::from(self.matched) <= nx * ny
            && self.local.len() == nx * ny
            && self.local.iter().all(|&[x, y, w]| {
                (-MAX_LOCAL..=MAX_LOCAL).contains(&x)
                    && (-MAX_LOCAL..=MAX_LOCAL).contains(&y)
                    && (0..=255).contains(&w)
                    && (w > 0 || (x == 0 && y == 0))
            })
    }
}

impl TryFrom<MotionWire> for RollingMotion {
    type Error = TrackingError;

    fn try_from(wire: MotionWire) -> Result<Self, Self::Error> {
        let MotionWire { detailed, raster, times, segments } = wire;
        validate_times(&times)?;
        validate_raster(raster)?;
        if segments.len() + 1 != times.len()
            || segments
                .iter()
                .any(|segment| matches!(segment, Segment::Measured(m) if !m.valid(detailed,raster)))
        {
            return Err(invalid("invalid rolling shutter evidence"));
        }
        Ok(Self { detailed, raster, times, segments })
    }
}

impl RollingMotion {
    /// Analyze every frame exactly once in order. No partial run is published.
    pub fn analyze<E: From<TrackingError>>(
        detailed: bool,
        times: &[TimelineTime],
        mut load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        mut canceled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        validate_times(times)?;
        check(&mut canceled)?;
        let first = load(0)?;
        let raster = [first.width(), first.height()];
        validate_raster(raster)?;
        let space = first.working_space();
        let mut previous = downsample(first, detailed, &mut canceled)?;
        let mut segments = Vec::with_capacity(times.len() - 1);
        progress(1, times.len());
        for index in 1..times.len() {
            check(&mut canceled)?;
            let frame = load(index)?;
            if [frame.width(), frame.height()] != raster {
                return Err(TrackingError::FrameExtentMismatch.into());
            }
            if frame.working_space() != space {
                return Err(invalid("rolling shutter frames changed working space").into());
            }
            let next = downsample(frame, detailed, &mut canceled)?;
            segments.push(analysis::measure(
                &previous,
                &next,
                raster,
                detailed,
                &mut canceled,
            )?);
            previous = next;
            progress(index + 1, times.len());
        }
        check(&mut canceled)?;
        Ok(Self {
            detailed,
            raster,
            times: times.into(),
            segments: segments.into_boxed_slice(),
        })
    }

    pub fn detailed(&self) -> bool {
        self.detailed
    }
    pub fn raster(&self) -> [u32; 2] {
        self.raster
    }
    pub fn times(&self) -> &[TimelineTime] {
        &self.times
    }

    /// Status of the interval `[times[i], times[i + 1]]`.
    pub fn evidence(&self, i: usize) -> Option<RollingEvidence> {
        Some(match self.segments.get(i)? {
            Segment::Cut => RollingEvidence::Cut,
            Segment::Insufficient => RollingEvidence::Insufficient,
            Segment::Measured(m) => RollingEvidence::Measured {
                confidence: m.confidence,
                support: m.support,
                matched: m.matched,
            },
        })
    }

    /// Transitive heap bytes in the persistent measurement arrays.
    pub fn retained_bytes(&self) -> usize {
        size_of_val(self.times.as_ref())
            + size_of_val(self.segments.as_ref())
            + self
                .segments
                .iter()
                .map(|s| match s {
                    Segment::Measured(m) => size_of_val(m.local.as_ref()),
                    _ => 0,
                })
                .sum::<usize>()
    }

    /// Evaluate a bounded scan at the requested author time. Out-of-range
    /// queries and unsupported intervals have no valid displacement.
    pub fn mesh(
        &self,
        time: TimelineTime,
        settings: RollingSettings,
    ) -> Result<Option<RollingMesh>, TrackingError> {
        settings.validate()?;
        projection::mesh(self, time, settings)
    }
}
