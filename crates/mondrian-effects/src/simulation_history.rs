//! A host owns source resolution and its lifetime. A solver only observes one
//! exact, retimed working picture at a time. No program callback may decode
//! media while authoring or inspecting a graph.

use crate::{AuxiliaryFloatFrame, EffectFrameExtent, EffectStageOrigin};
use mondrian_core::{EffectId, TimelineTime, VisualSourceReference};

/// Dependency admission runs before any frame graph exists. Select only
/// the authored ports that the corresponding simulation replays.
pub(crate) fn observes_history(
    kind: &crate::EffectType,
    parameter: &mondrian_core::ParameterId,
) -> bool {
    let is = |key| kind.parameter_id(key).is_ok_and(|id| &id == parameter);
    match kind {
        crate::EffectType::Shatter => is("custom_map") || is("gradient_layer"),
        crate::EffectType::WaveWorld => is("ground"),
        crate::EffectType::Foam => is("flow_map"),
        _ => false,
    }
}

impl SimulationSample {
    /// Verify a borrowed image in the consumer's working space before any
    /// solver samples it. No reader-owned image survives the next request.
    pub(crate) fn read<R: SimulationHistoryReader>(
        self,
        reader: &mut R,
    ) -> Result<AuxiliaryFloatFrame<'_>, SimulationHistoryError<R::Error>> {
        let picture = reader.read(self).map_err(|error| SimulationHistoryError::Source {
            source_key: Box::new(self.source),
            time: self.time,
            error,
        })?;
        let format = picture.frame.format();
        if picture.frame.extent().is_empty()
            || picture.frame.validate().is_err()
            || !format.alpha().is_straight_compatible()
            || format.precision() != crate::EffectWorkingPrecision::Float32
            || format.domain() != crate::EffectColorDomain::SceneLinearRgb
            || !picture.transform.into_iter().all(f32::is_finite)
        {
            return Err(SimulationHistoryError::Picture {
                source_key: Box::new(self.source),
                time: self.time,
            });
        }
        if size_of_val(picture.frame.pixels()) > self.available_bytes {
            return Err(SimulationHistoryError::Budget);
        }
        Ok(picture)
    }
}

/// Stable path to this graph invocation. It distinguishes root and repeated
/// child placements and temporal occurrences, but excludes the display time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SimulationOccurrence(pub [u8; 32]);

/// One root traversal shares this admission across all its placements and
/// temporal occurrences. A failed binding reserves nothing. Discard only
/// after the corresponding bound graphs have been released.
#[derive(Debug)]
pub struct SimulationHistoryBudget {
    remaining: usize,
}
impl SimulationHistoryBudget {
    pub const fn new(available_bytes: usize) -> Self {
        Self { remaining: available_bytes }
    }
    pub const fn remaining(&self) -> usize {
        self.remaining
    }
    pub(crate) fn retain<E>(&mut self, bytes: usize) -> Result<(), SimulationHistoryError<E>> {
        self.remaining = self.remaining.checked_sub(bytes).ok_or(SimulationHistoryError::Budget)?;
        Ok(())
    }
}

/// One calibrated external map on an exact graph invocation. Origin and now
/// are in the consumer's author clock, before Clip mapping and source retime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SimulationSource {
    pub occurrence: SimulationOccurrence,
    pub stage_index: usize,
    pub stage_origin: Option<EffectStageOrigin>,
    pub effect_id: EffectId,
    pub slot: u32,
    pub reference: VisualSourceReference,
    pub origin: TimelineTime,
    pub now: TimelineTime,
}

/// One sequential observation. `available_bytes` includes the picture and
/// all its host work, excluding already reserved solver and sibling states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimulationSample {
    pub source: SimulationSource,
    pub time: TimelineTime,
    pub field_extent: EffectFrameExtent,
    pub available_bytes: usize,
}

/// Only supply this token when it identifies the entire immutable history,
/// including child revisions, effective time mapping, working space, transform
/// and sampling. A current-picture key alone is insufficient.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SimulationRevision(pub [u8; 32]);

/// Borrowed picture protocol. A reader can drop the previous picture before
/// materializing the next. Errors keep their type, including Preview Pending.
pub trait SimulationHistoryReader {
    type Error;
    /// None explicitly requests a cold replay. It never admits stale reuse.
    fn revision(
        &mut self,
        source: SimulationSource,
    ) -> Result<Option<SimulationRevision>, Self::Error>;
    /// Read a single exact source. A transparent boundary is a real transparent
    /// picture, whereas an unavailable source must return an error.
    fn read(&mut self, request: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, Self::Error>;
    /// Release temporary pictures and their leases after each replay, also
    /// on failure. Readers borrowing permanent storage have nothing to release.
    fn finish_replay(&mut self) {}
    /// Check cancellation, including during pre-roll and checkpoint hits.
    fn check(&mut self) -> Result<(), Self::Error>;
}

/// Caller errors, resource admission and invalid pictures have distinct routes.
#[derive(Debug, thiserror::Error)]
pub enum SimulationHistoryError<E> {
    #[error("history source {source_key:?} failed at {time:?}: {error:?}")]
    Source {
        source_key: Box<SimulationSource>,
        time: TimelineTime,
        error: E,
    },
    #[error("history binding lost its authored stage or source")]
    Binding,
    #[error("history source {source_key:?} supplied an invalid picture at {time:?}")]
    Picture {
        source_key: Box<SimulationSource>,
        time: TimelineTime,
    },
    #[error("simulation history exceeds its working set or cold replay limit")]
    Budget,
    #[error("simulation replay failed: {0}")]
    Solver(String),
}

impl<E> From<mondrian_core::TimelineTimeError> for SimulationHistoryError<E> {
    fn from(error: mondrian_core::TimelineTimeError) -> Self {
        Self::Solver(error.to_string())
    }
}

#[cfg(test)]
mod tests;
