//! Evidence-first temporal routing. A map is frozen once, the actual owner
//! times are sorted and deduplicated, and only then are stage inputs requested.
//! No table scales with the candidate time span.
mod plan;
mod scatter;
#[cfg(test)]
mod tests;

pub use plan::{DisplacementPlan, DisplacementSample};
pub use scatter::CpuDisplacement;

use crate::{
    AuxiliaryCoordinateMapping, AuxiliaryFilter, AuxiliaryOutOfBounds, AuxiliarySampling,
    EffectFrameContext, EffectTemporalInputExtent, EffectTemporalSpan,
};
use mondrian_core::{Rational, TimelineTime};
use std::hash::{Hash, Hasher};

/// Independent of the existing per-prefix temporal expansion limits.
pub const MAX_DISPLACEMENT_SAMPLES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DisplacementError {
    #[error("invalid time-displacement controls or luminance coefficients")]
    Controls,
    #[error("time displacement is outside its owner interval")]
    OutsideOwner,
    #[error("time displacement cannot be represented at the requested precision")]
    Time,
    #[error(
        "time displacement needs a complete straight Float32 working picture on the declared grid"
    )]
    InvalidImage,
    #[error("time displacement requires a valid frozen map projection")]
    InvalidMap,
    #[error("time displacement exceeds the actual distinct sample limit")]
    SampleLimit,
    #[error("time displacement exceeds raster or allocation limits")]
    Capacity,
    #[error("time displacement requires {required} bytes, only {available} available")]
    Budget { required: usize, available: usize },
    #[error("time displacement sample does not match the next exact owner time")]
    Sequence,
    #[error("time displacement cannot publish an incomplete result")]
    Incomplete,
    #[error("time displacement cancelled")]
    Cancelled,
}

type Result<T> = std::result::Result<T, DisplacementError>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeDisplacementGrade {
    time: TimelineTime,
    fps: Rational,
    /// Signed number of quantization intervals spanning mid-gray to white.
    scale: f64,
    first: i32,
    last: i32,
    stretch: bool,
    luma: [f32; 3],
}

// Construction rejects all non-finite values.
impl Eq for TimeDisplacementGrade {}

impl Hash for TimeDisplacementGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.time.hash(state);
        self.fps.num.hash(state);
        self.fps.den.hash(state);
        self.scale.to_bits().hash(state);
        self.first.hash(state);
        self.last.hash(state);
        self.stretch.hash(state);
        for coefficient in self.luma {
            if coefficient == 0. {
                0u32.hash(state)
            } else {
                coefficient.to_bits().hash(state)
            }
        }
    }
}

impl TimeDisplacementGrade {
    /// Only whole time-grid steps within the requested maximum are eligible.
    /// The current sub-frame phase is retained. A zero-width grid is a bypass.
    pub fn new(
        max_seconds: f32,
        resolution_fps: f32,
        stretch: bool,
        frame: EffectFrameContext,
        time: TimelineTime,
        luma: [f32; 3],
    ) -> Result<Option<Self>> {
        if !(-3600.0..=3600.).contains(&max_seconds)
            || !(0.009995..=3600.).contains(&resolution_fps)
            || luma.iter().any(|v| !v.is_finite() || v.abs() > 2.)
            || (luma.iter().sum::<f32>() - 1.).abs() > 0.001
        {
            return Err(DisplacementError::Controls);
        }
        let range = frame.available_range();
        if !range.contains(time).map_err(|_| DisplacementError::Time)? {
            return Err(DisplacementError::OutsideOwner);
        }
        // Admitted rates are normal, with an exponent strictly below 23.
        // Express the authored binary value exactly instead of rounding to
        // a nominal integer fps or quantizing every owner time separately.
        let bits = resolution_fps.to_bits();
        let fps = Rational::new(
            i64::from((bits & 0x7f_ffff) | 0x80_0000),
            1_i64 << (150 - (bits >> 23)),
        )
        .reduce();
        let scale = f64::from(max_seconds) * f64::from(resolution_fps);
        let steps = scale.abs().floor() as i32;
        let bound = |room: TimelineTime, inclusive: bool| {
            let mut low = 0;
            let mut high = steps;
            while low < high {
                let mid = low + (high - low + 1) / 2;
                let left = i128::from(mid) * i128::from(fps.den) * i128::from(room.denominator());
                let right = i128::from(room.numerator()) * i128::from(fps.num);
                if left < right || inclusive && left == right {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            low
        };
        let first = -bound(
            time.checked_sub(range.start).map_err(|_| DisplacementError::Time)?,
            true,
        );
        let last = bound(
            range
                .end()
                .and_then(|end| end.checked_sub(time))
                .map_err(|_| DisplacementError::Time)?,
            false,
        );
        if first == last {
            return Ok(None);
        }
        Ok(Some(Self { time, fps, scale, first, last, stretch, luma }))
    }

    pub const fn owner_time(self) -> TimelineTime {
        self.time
    }

    pub const fn sampling(self) -> AuxiliarySampling {
        AuxiliarySampling::new(
            AuxiliaryCoordinateMapping::FrameTransform,
            AuxiliaryFilter::Linear,
            if self.stretch {
                AuxiliaryOutOfBounds::Clamp
            } else {
                AuxiliaryOutOfBounds::Transparent
            },
        )
    }

    /// Contract envelope only. Never enumerate all frames in this interval.
    pub fn temporal_extent(self) -> EffectTemporalInputExtent {
        let span = |steps: i32| {
            if steps == 0 {
                EffectTemporalSpan::None
            } else {
                EffectTemporalSpan::Finite(self.offset(steps))
            }
        };
        EffectTemporalInputExtent { past: span(-self.first), future: span(self.last) }
    }

    fn offset(self, k: i32) -> TimelineTime {
        // At most 12,960,000 ticks and at most 2^30 units per tick.
        TimelineTime::new(i64::from(k) * self.fps.den, self.fps.num)
            .expect("bounded time-grid offset at an admitted positive rate")
    }

    fn tick(self, associated: [f32; 4]) -> Result<i32> {
        let [r, g, b, a] = associated.map(f64::from);
        if a == 0. {
            return Ok(0);
        }
        if !associated.iter().all(|v| v.is_finite()) {
            return Err(DisplacementError::InvalidMap);
        }
        let [wr, wg, wb] = self.luma.map(f64::from);
        // Preserve the exact neutral value for any valid working primaries.
        let luminance = r + ((g - r) * wg + (b - r) * wb) / (wr + wg + wb);
        let signal = 2. * luminance.clamp(0., a) - a;
        Ok(((signal * self.scale).round() as i32).clamp(self.first, self.last))
    }
}

/// Consume only a complete result on the exact entering grid. The authored
/// map is independently required by the graph, never used as a fallback.
pub(crate) fn publish<E: From<DisplacementError> + From<crate::EffectFloatFrameError>>(
    primary: crate::EffectFloatFrameView<'_>,
    sources: &[Option<crate::AuxiliaryFloatFrame<'_>>],
    grade: TimeDisplacementGrade,
    checkpoint: &mut impl FnMut() -> std::result::Result<(), E>,
) -> std::result::Result<Vec<[f32; 4]>, E> {
    let [Some(map), Some(result)] = sources else {
        return Err(DisplacementError::Incomplete.into());
    };
    let extent = primary.extent();
    plan::Projection::new(grade, extent, primary.sampling(), *map)?;
    plan::check_image(result.frame)?;
    if result.frame.format().alpha() != mondrian_core::ColorFrameAlpha::StraightCoverage
        || result.frame.extent() != extent
        || result.frame.sampling() != primary.sampling()
        || result.transform != crate::IDENTITY_AFFINE
    {
        return Err(DisplacementError::InvalidImage.into());
    }
    checkpoint()?;
    let mut out = plan::reserve(result.frame.pixels().len())?;
    for group in result.frame.pixels().chunks(4096) {
        checkpoint()?;
        out.extend_from_slice(group);
    }
    Ok(out)
}
