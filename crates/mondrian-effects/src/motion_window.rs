//! Strictly ordered temporal neighbors for full-grid motion analysis.
//! Every sample retains the current subframe phase. Clipped endpoints are
//! represented once, irrespective of how much exposure falls on them.
use crate::{EffectFrameContext, EffectTemporalInputExtent, EffectTemporalSpan};
use mondrian_core::{TimelineTime, TimelineTimeError};

pub const MAX_FRAMES: usize = 15;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MotionWindow {
    shifts: Box<[TimelineTime]>,
    current: usize,
}

impl MotionWindow {
    pub(crate) fn resolve(
        frame: EffectFrameContext,
        time: TimelineTime,
        past: usize,
        future: usize,
    ) -> Result<Self, TimelineTimeError> {
        let range = frame.available_range();
        if past.saturating_add(future) >= MAX_FRAMES || !range.contains(time)? {
            return Err(TimelineTimeError::Overflow);
        }
        let fps = frame.frame_rate();
        let mut shifts = Vec::with_capacity(past + future + 1);
        for n in -(past as i64)..=future as i64 {
            let delta = TimelineTime::new(
                fps.den.checked_mul(n).ok_or(TimelineTimeError::Overflow)?,
                fps.num,
            )?;
            if range.contains(time.checked_add(delta)?)? {
                shifts.push(delta);
            }
        }
        let current = shifts.partition_point(|v| *v < TimelineTime::ZERO);
        Ok(Self { shifts: shifts.into_boxed_slice(), current })
    }

    pub fn shifts(&self) -> &[TimelineTime] {
        &self.shifts
    }
    pub fn current(&self) -> usize {
        self.current
    }

    pub(crate) fn extent(&self) -> EffectTemporalInputExtent {
        let past = TimelineTime::ZERO
            .checked_sub(self.shifts[0])
            .expect("exact small motion window");
        let future = self.shifts[self.shifts.len() - 1];
        let span = |v: TimelineTime| {
            if v.is_zero() {
                EffectTemporalSpan::None
            } else {
                EffectTemporalSpan::Finite(v)
            }
        };
        EffectTemporalInputExtent { past: span(past), future: span(future) }
    }
}
