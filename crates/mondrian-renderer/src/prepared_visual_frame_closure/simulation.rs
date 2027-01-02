//! A detached single-picture root on the pinned range. The owning invocation
//! supplies authority and instance path; the solver supplies only local time.
use super::*;
use crate::PreparedVisualRangeClosure;
use mondrian_effects::simulation_history::{SimulationOccurrence, SimulationSample};

mod asset;
mod visual;
pub use asset::{asset_simulation_revision, SimulationPictureHost};
pub use visual::SimulationVisualInput;

/// One exact external request. Rendering and registration stay in the normal
/// host adapters, so missing sources and transparent boundaries remain distinct.
pub enum PreparedSimulationPicture<T> {
    /// Pass the unchanged reference and projected time through the host's
    /// ordinary asset planner. It applies the source retime exactly once.
    Asset {
        reference: VisualSourceReference,
        sequence_time: TimelineTime,
    },
    /// Execute this independent root in the child working space, convert to
    /// the consumer's working space and release it before the next sample.
    Frame {
        closure: PreparedVisualFrameClosure<T>,
        time: VisualSourceTimeSample,
    },
    /// A valid transparent boundary with no decode.
    Transparent {
        time: VisualSourceTimeSample,
        revision: SequenceRevision,
        resolution: Resolution,
        sampling: mondrian_core::ImageSampling,
    },
    /// Preview-only substitution decision for the entire consumer.
    Unavailable(PreparedAuxiliaryVisualUnavailable),
}

/// An invocation checked once against its owning node and source snapshot.
pub struct SimulationConsumer<'a> {
    range: &'a PreparedVisualRangeClosure,
    owner: PreparedVisualFrameSourceContext,
    placement: Option<TimelineClipExecutionRef>,
    graph: &'a CompiledEffectGraph,
    occurrence: SimulationOccurrence,
    intent: crate::TimelineRenderIntent,
    policy: PreparedVisualChildCanvasPolicy,
}

impl<'a> SimulationConsumer<'a> {
    pub fn new<T>(
        range: &'a PreparedVisualRangeClosure,
        owner: &PreparedVisualFrameNode<T>,
        placement: Option<TimelineClipExecutionRef>,
        graph: &'a Arc<CompiledEffectGraph>,
        occurrence: SimulationOccurrence,
        policy: PreparedVisualChildCanvasPolicy,
    ) -> Result<Self, PreparedVisualFrameClosureError> {
        let invalid = |reason: &str| PreparedVisualFrameClosureError::Evaluation {
            sequence_id: owner.sequence_id(),
            frame: owner.frame(),
            reason: reason.into(),
        };
        let Some(program) = range.program(owner.sequence_id()) else {
            return Err(invalid("simulation owner is absent from the range"));
        };
        if !(Arc::ptr_eq(program, owner.program())
            || owner.program().is_auxiliary_preview_view_of(program))
        {
            return Err(invalid(
                "simulation Program is not the one pinned for this range",
            ));
        }
        let mut admitted = false;
        for element in &owner.evaluation().plan().elements {
            element.visit_effect_graphs(|actual, candidate| {
                admitted |= actual == placement && Arc::ptr_eq(candidate, graph);
                Ok::<_, PreparedVisualFrameClosureError>(())
            })?;
        }
        if !admitted {
            owner.evaluation().visit_temporal_auxiliary_demands(
                |key, candidate, _| {
                    admitted |= key.placement == placement && Arc::ptr_eq(candidate, graph);
                    Ok(())
                },
                |_| invalid("missing temporal simulation address"),
            )?;
        }
        if !admitted || !graph.needs_simulation_history() {
            return Err(invalid(
                "simulation graph does not belong to this exact invocation",
            ));
        }
        Ok(Self {
            range,
            owner: owner.source_context(),
            placement,
            graph,
            occurrence,
            policy,
            intent: owner.evaluation().plan().intent,
        })
    }

    /// The caller reserves the field and other live outputs before preparing
    /// this picture. Never retain the closure in an accumulating frame table.
    pub fn prepare<T>(
        &self,
        request: SimulationSample,
        mut evaluate: impl FnMut(
            &Arc<PreparedVisualProgram>,
            PreparedVisualFrameInvocation<'_>,
        ) -> Result<PreparedVisualFrameEvaluation<T>, String>,
    ) -> Result<PreparedSimulationPicture<T>, PreparedVisualFrameClosureError> {
        let source = request.source;
        let key = PreparedVisualAuxiliaryKey {
            placement: self.placement,
            stage_index: source.stage_index,
            slot: source.slot,
            address: PreparedVisualAuxiliaryAddress::Authored(source.reference),
        };
        let invalid =
            |reason: String| PreparedVisualFrameClosureError::AuxiliaryVisualSourcePreparation {
                key: Box::new(key),
                reason,
            };
        if !self.graph.owns_simulation_source(&source)
            || source.occurrence != self.occurrence
            || request.time < source.origin
            || request.time > source.now.max(source.origin)
            || PreparedVisualAuxiliaryKey::for_slot(self.graph, self.placement, source.slot)
                != Some(key)
        {
            return Err(invalid(
                "historical picture escaped its exact consumer".into(),
            ));
        }
        let program = self.owner.program();
        let sequence_time = match self.placement {
            Some(placement) => program
                .schedule()
                .clip_to_sequence_time(placement, request.time)
                .map_err(|e| invalid(e.to_string()))?,
            None => request.time,
        };
        if let VisualSourceReference::Asset { asset_id, .. } = source.reference {
            if !self.range.media_asset_ids().contains(&asset_id) {
                return Err(invalid(
                    "simulation Asset is absent from the admitted snapshot".into(),
                ));
            }
            return Ok(PreparedSimulationPicture::Asset {
                reference: source.reference,
                sequence_time,
            });
        }
        let mut resolve = |id| Ok(self.range.program(id).cloned());
        let mut active_path = Vec::new();
        for step in self.owner.instance_path() {
            if let Some(place) = step.placement()
                && !active_path.contains(&place.sequence_id)
            {
                active_path.push(place.sequence_id);
            }
        }
        if !active_path.contains(&program.sequence_id()) {
            active_path.push(program.sequence_id());
        }
        let mut builder = PreparedVisualFrameClosureBuilder {
            child_canvas_policy: self.policy,
            resolve_program: &mut resolve,
            evaluate: &mut evaluate,
            programs: HashMap::from([(program.sequence_id(), program.clone())]),
            nodes: Vec::new(),
            active_path,
            clip_effect_input_samples: 0,
        };
        let path = self.owner.instance_path();
        let result = match source.reference {
            VisualSourceReference::Sequence { .. } => builder.prepare_auxiliary_sequence(
                key,
                sequence_time,
                self.owner.color_context(),
                path,
                path.len(),
                self.intent,
            )?,
            VisualSourceReference::Clip { .. } => builder.prepare_auxiliary_clip_at(
                &self.owner,
                key,
                request.time,
                path.len(),
                self.intent,
            )?,
            _ => return Err(invalid("unsupported historical source".into())),
        };
        match result {
            PreparedAuxiliaryVisualSource::Child { child, time } => {
                Ok(PreparedSimulationPicture::Frame {
                    closure: PreparedVisualFrameClosure { root: child, nodes: builder.nodes },
                    time,
                })
            }
            PreparedAuxiliaryVisualSource::Transparent { time, revision, resolution, sampling } => {
                Ok(PreparedSimulationPicture::Transparent { time, revision, resolution, sampling })
            }
            PreparedAuxiliaryVisualSource::Unavailable(reason) => {
                Ok(PreparedSimulationPicture::Unavailable(reason))
            }
            _ => Err(invalid(
                "solver selected another reduction instead of a picture".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
