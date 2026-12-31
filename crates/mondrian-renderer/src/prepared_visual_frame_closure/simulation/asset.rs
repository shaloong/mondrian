//! Bind picture history before lowering either compositor. The
//! snapshot and the decode transport stay with the adapter. Both hosts use
//! the exact same clock mapping, occurrence identity and grant accounting.
use super::*;
use crate::CpuColorFrame;
use mondrian_effects::{
    simulation_history::{
        SimulationHistoryBudget, SimulationHistoryError, SimulationHistoryReader,
        SimulationRevision, SimulationSource,
    },
    AuxiliaryFloatFrame, AuxiliaryPolicy, AuxiliaryResolution,
};
use std::hash::{Hash, Hasher};

/// A single immutable source snapshot, borrowed by one frame traversal.
/// The host can retain one decoded picture between adjacent reads (e.g. a
/// frozen Still). It must release that picture before loading a different one.
pub trait SimulationPictureHost<T> {
    type Error: fmt::Debug;
    fn invalid(message: String) -> Self::Error;
    fn check(&mut self) -> Result<(), Self::Error>;
    /// Check that the Asset is available even when an exact checkpoint exists.
    /// Admission is tied to the consuming frame or temporal tap on the Sequence.
    fn revision(
        &mut self,
        owner: &PreparedVisualFrameNode<T>,
        reference: VisualSourceReference,
        admission_time: TimelineTime,
    ) -> Result<Option<SimulationRevision>, Self::Error>;
    /// Apply the source retime once, then decode on its actual working grid.
    fn load(
        &mut self,
        owner: &PreparedVisualFrameNode<T>,
        reference: VisualSourceReference,
        admission_time: TimelineTime,
        sequence_time: TimelineTime,
        available_bytes: usize,
    ) -> Result<&CpuColorFrame, Self::Error>;
    /// Render the exact requested Clip or Sequence on its frozen source grid.
    fn load_visual(
        &mut self,
        input: SimulationVisualInput<'_, T>,
    ) -> Result<&CpuColorFrame, Self::Error>;
    /// Drop the last working picture before admitting another graph.
    fn release(&mut self);
}

// All keys here are in-process only. Never persist Rust's Hash encoding.
struct Digest(blake3::Hasher);
impl Hasher for Digest {
    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    fn finish(&self) -> u64 {
        u64::from_le_bytes(self.0.finalize().as_bytes()[..8].try_into().unwrap())
    }
}

/// Derive a checkpoint proof from the complete validated decode configuration,
/// including the source revision and exact extent, excluding its time sample.
pub fn asset_simulation_revision(configuration: impl Hash) -> SimulationRevision {
    let mut digest = Digest(blake3::Hasher::new_derive_key(
        "mondrian simulation source v1",
    ));
    configuration.hash(&mut digest);
    SimulationRevision(*digest.0.finalize().as_bytes())
}

fn occurrence<T>(
    owner: &PreparedVisualFrameNode<T>,
    placement: Option<TimelineClipExecutionRef>,
) -> SimulationOccurrence {
    let mut digest = Digest(blake3::Hasher::new_derive_key(
        "mondrian simulation invocation v1",
    ));
    owner.sequence_id().hash(&mut digest);
    owner.sequence_revision().hash(&mut digest);
    owner.execution_resolution().hash(&mut digest);
    owner.color_context().working_color_space().hash(&mut digest);
    let normalize = |p: TimelineClipExecutionRef| TimelineClipExecutionRef {
        clip_time: TimelineTime::ZERO,
        ..p
    };
    for mut step in owner.instance_path().iter().copied() {
        match &mut step {
            PreparedVisualInstanceStep::Nested(edge) => edge.placement = normalize(edge.placement),
            PreparedVisualInstanceStep::Auxiliary(key) => {
                key.placement = key.placement.map(normalize)
            }
        }
        step.hash(&mut digest);
    }
    placement.map(normalize).hash(&mut digest);
    SimulationOccurrence(*digest.0.finalize().as_bytes())
}

struct Reader<'a, T, H> {
    node: &'a PreparedVisualFrameNode<T>,
    placement: Option<TimelineClipExecutionRef>,
    clock: AdmissionClock<'a>,
    host: &'a mut H,
}

enum AdmissionClock<'a> {
    Frame(&'a Arc<CompiledEffectGraph>),
    TemporalTap(&'a mondrian_effects::PreparedEffectTemporalExecution),
}

impl<T, H: SimulationPictureHost<T>> Reader<'_, T, H> {
    fn sequence_time(&self, time: TimelineTime) -> Result<TimelineTime, H::Error> {
        match self.placement {
            Some(placement) => self
                .node
                .program()
                .schedule()
                .clip_to_sequence_time(placement, time)
                .map_err(|e| H::invalid(e.to_string())),
            None => Ok(time),
        }
    }

    fn admission_time(&self, source: SimulationSource) -> Result<TimelineTime, H::Error> {
        match self.clock {
            AdmissionClock::Frame(_) => Ok(self.node.time()),
            AdmissionClock::TemporalTap(_) => self.sequence_time(source.now),
        }
    }
}

impl<T, H: SimulationPictureHost<T>> SimulationHistoryReader for Reader<'_, T, H> {
    type Error = H::Error;
    fn check(&mut self) -> Result<(), H::Error> {
        self.host.check()
    }
    fn finish_replay(&mut self) {
        self.host.release();
    }
    fn revision(
        &mut self,
        source: SimulationSource,
    ) -> Result<Option<SimulationRevision>, H::Error> {
        if !matches!(source.reference, VisualSourceReference::Asset { .. }) {
            // An owner revision alone does not prove the media, title fonts
            // and nested inputs reachable at every earlier instant.
            self.host.check()?;
            return Ok(None);
        }
        let admission_time = self.admission_time(source)?;
        self.host.revision(self.node, source.reference, admission_time)
    }
    fn read(&mut self, request: SimulationSample) -> Result<AuxiliaryFloatFrame<'_>, H::Error> {
        let frame = if matches!(
            request.source.reference,
            VisualSourceReference::Asset { .. }
        ) {
            let admission_time = self.admission_time(request.source)?;
            let time = self.sequence_time(request.time)?;
            self.host.load(
                self.node,
                request.source.reference,
                admission_time,
                time,
                request.available_bytes,
            )?
        } else {
            let (placement, graph) = match self.clock {
                AdmissionClock::Frame(graph) => (self.placement, graph),
                AdmissionClock::TemporalTap(execution) => {
                    let time = request.source.now;
                    let graph = execution
                        .graph_at(time)
                        .ok_or_else(|| H::invalid("simulation lost its temporal context".into()))?;
                    (
                        self.placement.map(|p| TimelineClipExecutionRef { clip_time: time, ..p }),
                        graph,
                    )
                }
            };
            self.host.load_visual(SimulationVisualInput {
                owner: self.node,
                graph,
                placement,
                request,
            })?
        };
        if frame.rgba_f32().color_space != self.node.color_context().working_color_space() {
            return Err(H::invalid(
                "simulation picture changed working space".into(),
            ));
        }
        Ok(AuxiliaryFloatFrame::new(
            crate::timeline_auxiliary_frame_view(frame),
            AuxiliaryPolicy::new(AuxiliaryResolution::Authored),
        ))
    }
}

impl<T> PreparedVisualFrameNode<T> {
    /// Both the ordinary executable plan and any extracted temporal prefixes.
    pub fn needs_simulation_history(&self) -> bool {
        self.has_simulation_history(false)
    }

    /// Visual inputs need a pinned range even when the visible sample
    /// itself is transparent and contributes no child node.
    pub fn needs_visual_simulation_history(&self) -> bool {
        self.has_simulation_history(true)
    }

    fn has_simulation_history(&self, visual_only: bool) -> bool {
        let occurrence = SimulationOccurrence([0; 32]);
        let visual = |source: SimulationSource| {
            !matches!(source.reference, VisualSourceReference::Asset { .. })
        };
        self.evaluation().temporal_batches().iter().any(|batch| {
            let execution = batch.execution();
            execution.needs_simulation_history()
                && (!visual_only || execution.simulation_sources(occurrence).any(visual))
        }) || self.evaluation().plan().elements.iter().any(|element| {
            element
                .visit_effect_graphs(|_, graph| {
                    if graph.needs_simulation_history()
                        && (!visual_only || graph.simulation_sources(occurrence).any(visual))
                    {
                        Err(())
                    } else {
                        Ok(())
                    }
                })
                .is_err()
        })
    }
}

impl<T: Clone> PreparedVisualFrameClosure<T> {
    /// Preserve the immutable author closure and return a private execution
    /// view only when at least one live graph needs historical pictures.
    /// The returned byte count is held until all bound graphs are released.
    pub fn bind_simulations<H: SimulationPictureHost<T>>(
        &self,
        available_bytes: u64,
        host: &mut H,
    ) -> Result<Option<(Self, u64)>, H::Error> {
        if !self.nodes.iter().any(PreparedVisualFrameNode::needs_simulation_history) {
            return Ok(None);
        }
        let available = usize::try_from(available_bytes).unwrap_or(usize::MAX);
        let mut budget = SimulationHistoryBudget::new(available);
        let mut bound = self.clone();
        for (owner, output) in self.nodes.iter().zip(&mut bound.nodes) {
            if !owner.needs_simulation_history() {
                continue;
            }
            let mut updated_plan = None;
            for (index, element) in owner.evaluation().plan().elements.iter().enumerate() {
                element.visit_effect_graphs(|placement, graph| {
                    if !graph.needs_simulation_history() {
                        return Ok(());
                    }
                    let id = occurrence(owner, placement);
                    let result = graph.bind_simulation_history(
                        id,
                        &mut budget,
                        &mut Reader {
                            node: owner,
                            placement,
                            clock: AdmissionClock::Frame(graph),
                            host,
                        },
                    );
                    let graph = result.map_err(|e| match e {
                        SimulationHistoryError::Source { error, .. } => error,
                        other => H::invalid(other.to_string()),
                    })?;
                    let plan =
                        updated_plan.get_or_insert_with(|| owner.evaluation().plan().clone());
                    let element = &mut plan.elements[index];
                    if let Some(placement) = placement {
                        crate::timeline_temporal::replace_effect_graph(
                            std::slice::from_mut(element),
                            placement,
                            graph,
                        )
                        .map_err(|e| H::invalid(e.to_string()))?;
                    } else if let TimelineRenderPlanElement::TimelineGrade(grade) = element {
                        grade.effect_graph = graph;
                    } else {
                        return Err(H::invalid("simulation lost its Clip placement".into()));
                    }
                    Ok::<_, H::Error>(())
                })?;
            }
            if let Some(plan) = updated_plan {
                output.evaluation.frame = output
                    .evaluation
                    .frame
                    .clone()
                    .try_with_execution_plan(plan)
                    .map_err(|e| H::invalid(e.to_string()))?;
            }
            output.evaluation.frame.try_bind_simulation_history(|placement, execution| {
                let placement = Some(placement);
                let result = execution.bind_simulation_history(
                    occurrence(owner, placement),
                    &mut budget,
                    &mut Reader {
                        node: owner,
                        placement,
                        clock: AdmissionClock::TemporalTap(execution),
                        host,
                    },
                );
                result.map_err(|e| match e {
                    SimulationHistoryError::Source { error, .. } => error,
                    other => H::invalid(other.to_string()),
                })
            })?;
        }
        host.check()?;
        Ok(Some((bound, (available - budget.remaining()) as u64)))
    }
}
