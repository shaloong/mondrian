//! Exact frame coverage for stateful CPU complete-image processors.
//!
//! The compiled Definition stage supplies author time and occurrence identity.
//! Preflight and execution consume the same kind of cursor. The processor bank
//! owns the only live instance and decides whether its resource grant fits.

use crate::{
    graph::EffectStageOrigin, CompiledEffectGraph, CompiledEffectStageBinding,
    CustomEffectProcessorBinding, EffectExecutionAdmissionError, EffectGraphNodeId,
    EffectGraphNodeKind, EffectProcessingBackend, EffectProcessorOccurrenceId, EffectRenderOp,
    EffectResourceLifetime, EffectStateModel, EffectWorkingPrecision,
};
use mondrian_core::{
    timeline_data::TimelineClipExecutionRef, ClipId, FrameRounding, Rational, SequenceId,
    SequenceRevision, TimelineTime,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OrderedPlacement {
    sequence: SequenceId,
    revision: SequenceRevision,
    clip: ClipId,
}

/// Stable parent placements of a stateful Effect within the captured visual
/// program. Each placement of a child Sequence owns its own processor state.
/// The empty path denotes the root of the execution.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct EffectSequentialRenderScope(Option<Arc<[OrderedPlacement]>>);

impl EffectSequentialRenderScope {
    /// An Effect in the root visual program.
    pub const ROOT: Self = Self(None);

    /// Derive a path from current nested placements, outermost first. Clip-local
    /// time and Transition endpoint role can change as the same placement plays.
    pub fn from_nested_placements(
        placements: impl IntoIterator<Item = TimelineClipExecutionRef>,
    ) -> Self {
        let mut placements = placements.into_iter().peekable();
        Self(placements.peek().is_some().then(|| {
            placements
                .map(|placement| OrderedPlacement {
                    sequence: placement.sequence_id,
                    revision: placement.sequence_revision,
                    clip: placement.clip_id,
                })
                .collect()
        }))
    }
}

/// An inclusive, unit-step range on the effect owner's native frame grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectSequentialFrameRange {
    first: i64,
    last: i64,
    rate: Rational,
}

impl EffectSequentialFrameRange {
    /// First frame the same instance must render.
    pub const fn first(self) -> i64 {
        self.first
    }

    /// Last frame the same instance must render.
    pub const fn last(self) -> i64 {
        self.last
    }

    /// Native frame rate in frames per second.
    pub const fn frame_rate(self) -> Rational {
        self.rate
    }
}

/// Why the requested output cannot preserve one ordered effect occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectSequentialRenderError {
    /// The compiler did not bind one reachable complete-image processor.
    #[error("ordered effect stage {stage_index} needs one reachable, compiler-owned complete-image processor with a native frame grid")]
    Stage { stage_index: usize },
    /// The actual effect evaluation fell between native progressive frames.
    #[error("ordered effect {occurrence_id:?} has no integral native frame at {time:?}")]
    OffGrid {
        occurrence_id: EffectProcessorOccurrenceId,
        time: TimelineTime,
    },
    /// The same author ID was used by a different binding, range or preparation.
    #[error("ordered effect {occurrence_id:?} changed its occurrence binding or preparation")]
    BindingChanged {
        occurrence_id: EffectProcessorOccurrenceId,
    },
    /// A frame was repeated, skipped, or arrived after the completed interval.
    #[error("ordered effect {occurrence_id:?} expected frame {expected:?}, received {actual}")]
    FrameOrder {
        occurrence_id: EffectProcessorOccurrenceId,
        expected: Option<i64>,
        actual: i64,
    },
    /// A temporal input requested an admitted upstream sample before it completed.
    #[error(
        "ordered effect {occurrence_id:?} has not completed input frame {requested}; next upstream frame is {next}"
    )]
    InputPending {
        occurrence_id: EffectProcessorOccurrenceId,
        requested: i64,
        next: i64,
    },
    /// The completed sample is unavailable in the same invocation profile.
    #[error("ordered effect {occurrence_id:?} has no retained output for frame {frame}")]
    HistoryUnavailable {
        occurrence_id: EffectProcessorOccurrenceId,
        frame: i64,
    },
    /// Preflight or the actual executor failed to cover the entire interval.
    #[error("ordered effect {occurrence_id:?} still needs frames {next} through {last}")]
    Incomplete {
        occurrence_id: EffectProcessorOccurrenceId,
        next: i64,
        last: i64,
    },
    /// This action would advance the original state through a different route.
    #[error("ordered effect {occurrence_id:?} requires a top-level complete-image render on its admitted instance")]
    Action {
        occurrence_id: EffectProcessorOccurrenceId,
    },
    /// An active occurrence cannot remain resident within the processor grant.
    #[error("ordered effect {occurrence_id:?} cannot remain resident within the processor grant")]
    Residency {
        occurrence_id: EffectProcessorOccurrenceId,
    },
    /// This exclusive session already has a render that needs closing.
    #[error("the execution session already owns an ordered effect render")]
    AlreadyRunning,
    /// A previous failure or cancellation invalidated the running attempt.
    #[error("the ordered effect render attempt is no longer valid")]
    Aborted,
}

#[derive(Clone, Copy)]
pub(crate) struct SequentialFrame<'a> {
    pub(crate) occurrence_id: EffectProcessorOccurrenceId,
    pub(crate) revision: u64,
    pub(crate) range: EffectSequentialFrameRange,
    pub(crate) frame: i64,
    origin: EffectStageOrigin,
    origin_proof: &'a Arc<()>,
}

/// One published processor value in the exact sampling profile of its run.
#[derive(Debug)]
pub(crate) struct OrderedImage {
    pub(crate) key: OrderedImageKey,
    pub(crate) image: crate::EffectFloatImage,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OrderedImageKey {
    pub(crate) preparation: crate::EffectFloatProcessorPreparation,
    pub(crate) scope: EffectSequentialRenderScope,
    pub(crate) frame: i64,
    pub(crate) seed: i64,
    pub(crate) sampling: mondrian_core::ImageSampling,
}

impl<'a> SequentialFrame<'a> {
    fn from_stage(
        graph: &CompiledEffectGraph,
        stage: &'a CompiledEffectStageBinding,
    ) -> Result<(EffectGraphNodeId, Self), EffectSequentialRenderError> {
        let invalid = || EffectSequentialRenderError::Stage { stage_index: stage.stage_index() };
        let &(context, time) = stage.sequential_sample.as_deref().ok_or_else(invalid)?;
        let (origin, origin_proof) = stage.sealed_origin().ok_or_else(invalid)?;
        let (node_id, binding) = graph.stateful_image_processor(stage).ok_or_else(invalid)?;
        let occurrence_id = binding.author_occurrence_id().ok_or_else(invalid)?;
        let off_grid = || EffectSequentialRenderError::OffGrid { occurrence_id, time };
        let rate = context.frame_rate();
        let (first, last) = context.available_frames().map_err(|_| off_grid())?;
        let position =
            time.to_frame_position(rate, FrameRounding::Floor).map_err(|_| off_grid())?;
        if TimelineTime::from_frame_position(position).map_err(|_| off_grid())? != time {
            return Err(off_grid());
        }
        Ok((
            node_id,
            Self {
                occurrence_id,
                revision: binding.revision(),
                range: EffectSequentialFrameRange { first, last, rate },
                frame: position.frame,
                origin,
                origin_proof,
            },
        ))
    }
}

impl CompiledEffectGraph {
    /// Follow real dependencies backward from the host-proven entering values
    /// of direct temporal consumers. Unrelated stages need no history backing.
    fn ordered_image_sources(&self) -> HashSet<EffectGraphNodeId> {
        let mut sources = HashSet::new();
        for id in self.schedule().ordered_nodes.iter().rev().copied() {
            let Some(node) = self.graph().node(id) else {
                continue;
            };
            if sources.contains(&id) {
                sources.extend(node.input_ids());
            } else if let EffectGraphNodeKind::UnaryEffect {
                op: EffectRenderOp::Custom { processor: Some(binding), .. },
                ..
            }
            | EffectGraphNodeKind::DomainEffect {
                op: EffectRenderOp::Custom { processor: Some(binding), .. },
                ..
            } = &node.kind
                && binding.requires_input_service()
                && let Some(stage) = self.processor_input_stage(id)
            {
                sources.insert(stage.input_value());
            }
        }
        sources
    }

    /// Check the complete CPU Float32 image route for a visible interactive
    /// preview. A required-order stage must explicitly offer an approximation.
    pub fn admit_interactive_preview_image_graph(
        &self,
    ) -> Result<(), EffectExecutionAdmissionError> {
        let envelope = self.execution_envelope();
        envelope.admit_execution_mode(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32,
        )?;
        envelope.admit_current_frame_input()?;
        for stage in self.stage_bindings() {
            let contract = stage.contract();
            if contract.state_model == EffectStateModel::StatefulSequential {
                if self.interactive_preview_processor(stage).is_none() {
                    return Err(
                        EffectExecutionAdmissionError::InteractivePreviewUnsupported {
                            stage_index: stage.stage_index(),
                        },
                    );
                }
            } else if contract.resource_lifetime == EffectResourceLifetime::ContinuitySession {
                return Err(EffectExecutionAdmissionError::ContinuitySessionRequired);
            }
        }
        Ok(())
    }

    pub(crate) fn stateful_stage_for_node(
        &self,
        node: EffectGraphNodeId,
    ) -> Option<&CompiledEffectStageBinding> {
        if !self.execution_envelope().requires_continuity_session() {
            return None;
        }
        self.stage_bindings().iter().find(|stage| {
            stage.contract().state_model == EffectStateModel::StatefulSequential
                && stage.emitted_nodes().contains(&node)
        })
    }

    pub(crate) fn interactive_preview_processor(
        &self,
        stage: &CompiledEffectStageBinding,
    ) -> Option<EffectGraphNodeId> {
        stage.sealed_origin()?;
        let (node, binding) = self.stateful_image_processor(stage)?;
        (binding.supports_interactive_preview() && binding.factory_contract_matches())
            .then_some(node)
    }

    fn stateful_image_processor(
        &self,
        stage: &CompiledEffectStageBinding,
    ) -> Option<(EffectGraphNodeId, &CustomEffectProcessorBinding)> {
        let mut processor = None;
        for &node_id in stage.emitted_nodes() {
            let Some(node) = self.graph().node(node_id) else {
                continue;
            };
            let op = match &node.kind {
                EffectGraphNodeKind::UnaryEffect { op, .. }
                | EffectGraphNodeKind::CustomSource { op, .. }
                | EffectGraphNodeKind::DomainEffect { op, .. } => op,
                _ => continue,
            };
            let EffectRenderOp::Custom { processor: Some(binding), .. } = op else {
                continue;
            };
            if processor.is_some()
                || !self.schedule().ordered_nodes.contains(&node_id)
                || binding.author_occurrence_id().is_none()
                || binding.float32_factory().is_none()
                || !binding.supports_image_output()
            {
                return None;
            }
            processor = Some((node_id, binding));
        }
        processor
    }

    fn visit_sequential_frames(
        &self,
        mut visit: impl FnMut(
            EffectGraphNodeId,
            SequentialFrame<'_>,
        ) -> Result<(), EffectSequentialRenderError>,
    ) -> Result<(), EffectExecutionAdmissionError> {
        let envelope = self.execution_envelope();
        envelope.admit_execution_mode(
            EffectProcessingBackend::Cpu,
            EffectWorkingPrecision::Float32,
        )?;
        envelope.admit_current_frame_input()?;
        let mut has_frame = false;
        for stage in self.stage_bindings() {
            if stage.contract().state_model == EffectStateModel::StatefulSequential {
                has_frame = true;
                let (node, frame) = SequentialFrame::from_stage(self, stage)?;
                visit(node, frame)?;
            } else if stage.contract().resource_lifetime
                == EffectResourceLifetime::ContinuitySession
            {
                return Err(EffectSequentialRenderError::Stage {
                    stage_index: stage.stage_index(),
                }
                .into());
            }
        }
        if !has_frame {
            return Err(EffectExecutionAdmissionError::ContinuitySessionRequired);
        }
        Ok(())
    }

    pub(crate) fn sequential_frame_for_node(
        &self,
        node: EffectGraphNodeId,
    ) -> Result<Option<SequentialFrame<'_>>, EffectSequentialRenderError> {
        let Some(stage) = self.stateful_stage_for_node(node) else {
            return Ok(None);
        };
        let (processor, frame) = SequentialFrame::from_stage(self, stage)?;
        Ok((processor == node).then_some(frame))
    }

    /// Whether the final graph value is itself an ordered processor's image.
    /// A completed value can supply an input without re-executing its ancestors.
    pub fn has_ordered_image_output(&self) -> bool {
        self.ordered_image_output_frame().is_ok_and(|frame| frame.is_some())
    }

    pub(crate) fn ordered_image_output_frame(
        &self,
    ) -> Result<Option<SequentialFrame<'_>>, EffectSequentialRenderError> {
        match self.graph().output {
            Some(node) if !self.domain_plan().requires_conversion() => {
                self.sequential_frame_for_node(node)
            }
            _ => Ok(None),
        }
    }
}

#[derive(Debug)]
struct Occurrence {
    revision: u64,
    range: EffectSequentialFrameRange,
    origin: EffectStageOrigin,
    origin_proof: Arc<()>,
    next: Option<i64>,
    retains_output: bool,
}

impl Occurrence {
    fn new(frame: SequentialFrame<'_>) -> Self {
        Self {
            revision: frame.revision,
            range: frame.range,
            origin: frame.origin,
            origin_proof: Arc::clone(frame.origin_proof),
            next: Some(frame.range.first),
            retains_output: false,
        }
    }

    fn check_binding(&self, frame: SequentialFrame<'_>) -> Result<(), EffectSequentialRenderError> {
        if self.revision != frame.revision
            || self.range != frame.range
            || self.origin != frame.origin
            || !Arc::ptr_eq(&self.origin_proof, frame.origin_proof)
        {
            return Err(EffectSequentialRenderError::BindingChanged {
                occurrence_id: frame.occurrence_id,
            });
        }
        Ok(())
    }

    fn check(&self, frame: SequentialFrame<'_>) -> Result<(), EffectSequentialRenderError> {
        self.check_binding(frame)?;
        if self.next != Some(frame.frame) {
            return Err(EffectSequentialRenderError::FrameOrder {
                occurrence_id: frame.occurrence_id,
                expected: self.next,
                actual: frame.frame,
            });
        }
        Ok(())
    }

    fn advance(&mut self, frame: SequentialFrame<'_>) {
        self.next = if frame.frame == self.range.last {
            None
        } else {
            frame.frame.checked_add(1)
        };
    }
}

/// Collects one cursor per occurrence from the scheduled compiled graphs.
/// Feed graphs in actual output execution order before calling `seal`.
#[derive(Debug, Default)]
pub struct EffectSequentialRenderPreflight {
    plan: EffectSequentialRender,
    failure: Option<EffectExecutionAdmissionError>,
}

impl EffectSequentialRenderPreflight {
    /// Observe the original root graph for one actual output sample.
    pub fn observe_graph(
        &mut self,
        graph: &CompiledEffectGraph,
    ) -> Result<(), EffectExecutionAdmissionError> {
        self.observe_graph_in_scope(graph, &EffectSequentialRenderScope::ROOT)
    }

    /// Observe the original graph in its admitted current visual instance.
    pub fn observe_graph_in_scope(
        &mut self,
        graph: &CompiledEffectGraph,
        scope: &EffectSequentialRenderScope,
    ) -> Result<(), EffectExecutionAdmissionError> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if !graph.execution_envelope().requires_continuity_session() {
            return Ok(());
        }
        let sources = graph.ordered_image_sources();
        let result = graph.visit_sequential_frames(|node, frame| {
            let occurrences = self.plan.occurrences.entry(frame.occurrence_id).or_default();
            let run = occurrences.entry(scope.clone()).or_insert_with(|| Occurrence::new(frame));
            run.check(frame)?;
            run.retains_output |= sources.contains(&node);
            run.advance(frame);
            Ok(())
        });
        self.failure = result.as_ref().err().copied();
        result
    }

    /// Seal only complete ranges, then rewind their cursors for actual DSP.
    pub fn seal(mut self) -> Result<EffectSequentialRender, EffectExecutionAdmissionError> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        self.plan.check_complete()?;
        for run in self.plan.occurrences.values_mut().flat_map(HashMap::values_mut) {
            run.next = Some(run.range.first);
        }
        Ok(self.plan)
    }
}

/// Preflighted coverage, consumed by one exclusive Effect execution session.
#[derive(Debug, Default)]
pub struct EffectSequentialRender {
    occurrences:
        HashMap<EffectProcessorOccurrenceId, HashMap<EffectSequentialRenderScope, Occurrence>>,
    pub(crate) aborted: bool,
    pub(crate) images: VecDeque<OrderedImage>,
    image_bytes: usize,
}

impl EffectSequentialRender {
    /// Whether preflight found any sequential occurrences.
    pub fn is_empty(&self) -> bool {
        self.occurrences.is_empty()
    }

    pub(crate) fn contains_author_occurrence(&self, id: EffectProcessorOccurrenceId) -> bool {
        self.occurrences.contains_key(&id)
    }

    pub(crate) fn check(
        &self,
        frame: SequentialFrame<'_>,
        scope: &EffectSequentialRenderScope,
    ) -> Result<(), EffectSequentialRenderError> {
        if self.aborted {
            return Err(EffectSequentialRenderError::Aborted);
        }
        self.occurrences
            .get(&frame.occurrence_id)
            .and_then(|occurrences| occurrences.get(scope))
            .ok_or(EffectSequentialRenderError::Action { occurrence_id: frame.occurrence_id })?
            .check(frame)
    }

    pub(crate) fn admit_graph(
        &self,
        graph: &CompiledEffectGraph,
        scope: &EffectSequentialRenderScope,
    ) -> Result<(), EffectExecutionAdmissionError> {
        graph.visit_sequential_frames(|_, frame| self.check(frame, scope))
    }

    fn completed_occurrence(
        &self,
        frame: SequentialFrame<'_>,
        scope: &EffectSequentialRenderScope,
    ) -> Result<&Occurrence, EffectSequentialRenderError> {
        if self.aborted {
            return Err(EffectSequentialRenderError::Aborted);
        }
        let occurrence = self
            .occurrences
            .get(&frame.occurrence_id)
            .and_then(|scopes| scopes.get(scope))
            .ok_or(EffectSequentialRenderError::Action { occurrence_id: frame.occurrence_id })?;
        occurrence.check_binding(frame)?;
        if frame.frame < occurrence.range.first || frame.frame > occurrence.range.last {
            return Err(EffectSequentialRenderError::FrameOrder {
                occurrence_id: frame.occurrence_id,
                expected: occurrence.next,
                actual: frame.frame,
            });
        }
        if let Some(next) = occurrence.next
            && frame.frame >= next
        {
            return Err(EffectSequentialRenderError::InputPending {
                occurrence_id: frame.occurrence_id,
                requested: frame.frame,
                next,
            });
        }
        Ok(occurrence)
    }

    pub(crate) fn admit_input_graph(
        &self,
        graph: &CompiledEffectGraph,
        scope: &EffectSequentialRenderScope,
    ) -> Result<(), EffectExecutionAdmissionError> {
        graph
            .visit_sequential_frames(|_, frame| self.completed_occurrence(frame, scope).map(|_| ()))
    }

    pub(crate) fn retains_output(
        &self,
        frame: SequentialFrame<'_>,
        scope: &EffectSequentialRenderScope,
    ) -> bool {
        self.completed_occurrence(frame, scope).is_ok_and(|run| run.retains_output)
    }

    pub(crate) fn image_index(
        &self,
        frame: SequentialFrame<'_>,
        key: &OrderedImageKey,
    ) -> Result<usize, EffectSequentialRenderError> {
        self.image_index_matching(frame, &key.scope, |recorded| recorded == key)
    }

    pub(crate) fn image_index_matching(
        &self,
        frame: SequentialFrame<'_>,
        scope: &EffectSequentialRenderScope,
        matches_profile: impl Fn(&OrderedImageKey) -> bool,
    ) -> Result<usize, EffectSequentialRenderError> {
        self.completed_occurrence(frame, scope)?;
        self.images
            .iter()
            .rposition(|image| {
                let key = &image.key;
                key.frame == frame.frame
                    && key.preparation.occurrence_id == frame.occurrence_id
                    && &key.scope == scope
                    && matches_profile(key)
            })
            .ok_or(EffectSequentialRenderError::HistoryUnavailable {
                occurrence_id: frame.occurrence_id,
                frame: frame.frame,
            })
    }

    pub(crate) fn retained_image_bytes(&self) -> usize {
        self.image_bytes.saturating_add(
            self.images.capacity().saturating_mul(std::mem::size_of::<OrderedImage>()),
        )
    }

    pub(crate) fn reserve_image_slot(&mut self) -> Result<(), crate::EffectFloatFrameError> {
        self.images.try_reserve(1).map_err(|_| {
            crate::EffectFloatFrameError::AllocationUnavailable {
                required_bytes: self
                    .retained_image_bytes()
                    .saturating_add(std::mem::size_of::<OrderedImage>()),
            }
        })
    }

    pub(crate) fn push_image(&mut self, image: OrderedImage) {
        self.image_bytes += image.image.retained_bytes();
        self.images.push_back(image);
    }

    pub(crate) fn evict_image(&mut self, keep: Option<&mut usize>) -> bool {
        let index = usize::from(keep.as_ref().is_some_and(|index| **index == 0));
        let Some(image) = self.images.remove(index) else {
            return false;
        };
        if let Some(keep) = keep
            && index < *keep
        {
            *keep -= 1;
        }
        self.image_bytes -= image.image.retained_bytes();
        if self.images.is_empty() {
            self.clear_images();
        }
        true
    }

    pub(crate) fn clear_images(&mut self) {
        self.images = VecDeque::new();
        self.image_bytes = 0;
    }

    pub(crate) fn advance(
        &mut self,
        frame: SequentialFrame<'_>,
        scope: &EffectSequentialRenderScope,
    ) {
        self.occurrences
            .get_mut(&frame.occurrence_id)
            .and_then(|occurrences| occurrences.get_mut(scope))
            .expect("checked occurrence")
            .advance(frame);
    }

    pub(crate) fn check_complete(&self) -> Result<(), EffectSequentialRenderError> {
        if self.aborted {
            return Err(EffectSequentialRenderError::Aborted);
        }
        for (&occurrence_id, occurrences) in &self.occurrences {
            for run in occurrences.values() {
                let Some(next) = run.next else { continue };
                return Err(EffectSequentialRenderError::Incomplete {
                    occurrence_id,
                    next,
                    last: run.range.last,
                });
            }
        }
        Ok(())
    }
}
