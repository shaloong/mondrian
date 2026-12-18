//! Frozen child source definitions; pixels still use the original source owner.

use super::*;
use std::collections::HashMap;

use mondrian_core::timeline_data::ClipContent;
use mondrian_core::{ClipId, Resolution, SequenceId};
use mondrian_renderer::{
    PreparedVisualChildCanvasPolicy, PreparedVisualFrameNode, PreparedVisualFrameSourceContext,
    PreparedVisualNestedSample, PreparedVisualProgram,
};
use mondrian_timeline::sequence::{ProgramColorContext, MAX_NESTED_SEQUENCE_RENDER_DEPTH};

#[cfg(test)]
#[path = "child_tests.rs"]
mod tests;

#[derive(Debug, Clone)]
pub(super) struct SourceDomain {
    pub(super) program: Arc<PreparedVisualProgram>,
    pub(super) resolution: Resolution,
    pub(super) color: ProgramColorContext,
}

/// Source-only metadata captured by the original preparation. This owns no
/// author model, execution Session, decoder, pixels or dispatch authority.
#[derive(Debug)]
pub(crate) struct PreviewProcessorSourceDefinitions {
    programs: HashMap<SequenceId, Result<Arc<PreparedVisualProgram>, PreviewUnavailability>>,
    pub(super) domains: Vec<SourceDomain>,
    pub(super) policy: PreparedVisualChildCanvasPolicy,
}

fn runtime_clip_children(
    element: &mondrian_renderer::TimelineRenderPlanElement,
) -> impl Iterator<Item = &mondrian_renderer::TimelineNestedSequencePlan> {
    use mondrian_renderer::{
        TimelineRenderPlanElement as Element, TimelineTransitionInputPlan as Endpoint,
    };
    fn nested(input: &Endpoint) -> Option<&mondrian_renderer::TimelineNestedSequencePlan> {
        match input {
            Endpoint::NestedSequence(plan) => Some(plan),
            _ => None,
        }
    }
    let children = match element {
        Element::NestedSequence(plan) => [Some(plan), None],
        Element::CrossDissolve(plan) => [nested(&plan.left), nested(&plan.right)],
        _ => [None, None],
    };
    children
        .into_iter()
        .flatten()
        .filter(|plan| plan.effect_graph.requires_processor_input_service())
}

/// Metadata reachable by runtime image fetches from this actual frame. The
/// ordered Transition also exposes its historical lower stack.
pub(super) fn declared_processor_sources<'a>(
    program: &'a PreparedVisualProgram,
    elements: &[mondrian_renderer::TimelineRenderPlanElement],
) -> Result<Vec<(ClipId, &'a ClipContent)>, PreviewUnavailability> {
    use mondrian_renderer::{
        TimelineRenderPlanElement as Element, TimelineTransitionInputPlan as Endpoint,
    };
    let failed = |reason: String| {
        PreviewUnavailability::failed(PreviewOutputStage::TimelineEvaluation, reason)
    };
    let schedule = program.schedule();
    let mut declared = Vec::new();
    let mut roots = Vec::new();
    let mut adjustments = Vec::new();
    let mut add = |placement: mondrian_core::timeline_data::TimelineClipExecutionRef,
                   graph: &mondrian_effects::CompiledEffectGraph| {
        if graph.requires_processor_input_service() {
            roots.push(placement.clip_id);
        }
    };
    for element in elements {
        match element {
            Element::Media(plan) => add(plan.placement, &plan.effect_graph),
            Element::BasicTitle(plan) => add(plan.placement, &plan.effect_graph),
            Element::SolidColor(plan) => add(plan.placement, &plan.effect_graph),
            Element::NestedSequence(plan) => add(plan.placement, &plan.effect_graph),
            Element::CrossDissolve(plan) => {
                for input in [&plan.left, &plan.right] {
                    match input {
                        Endpoint::Media(plan) => add(plan.placement, &plan.effect_graph),
                        Endpoint::BasicTitle(plan) => add(plan.placement, &plan.effect_graph),
                        Endpoint::SolidColor(plan) => add(plan.placement, &plan.effect_graph),
                        Endpoint::NestedSequence(plan) => add(plan.placement, &plan.effect_graph),
                        Endpoint::Transparent => {}
                    }
                }
            }
            Element::RegisteredTransition(plan) => {
                let binding = plan
                    .evaluator()
                    .binding()
                    .named_inputs()
                    .ok_or_else(|| failed("registered source has no named layout".into()))?;
                let id = program
                    .validate_transition_input_binding(binding)
                    .map_err(|error| failed(error.to_string()))?;
                declared.extend(
                    schedule
                        .transition_source_clips(id)
                        .map_err(|error| failed(error.to_string()))?,
                );
            }
            Element::Adjustment(plan) => {
                add(plan.placement, &plan.effect_graph);
                if plan.effect_graph.requires_processor_input_service() {
                    adjustments.push(plan.placement);
                }
            }
            Element::TimelineGrade(_) => {}
        }
    }
    declared.extend(
        program
            .adjustment_source_inventory(adjustments)
            .map_err(|error| failed(error.to_string()))?
            .clips,
    );
    roots.extend(declared.iter().map(|(id, _)| *id));
    declared.extend(schedule.image_dependencies(roots));
    Ok(declared)
}

pub(super) fn runtime_source_clips(
    schedule: &mondrian_timeline::PreparedVisualSchedule,
) -> impl Iterator<Item = (ClipId, &ClipContent)> {
    schedule
        .source_clips()
        .chain(schedule.image_dependencies(schedule.source_clips().map(|(id, _)| id)))
}

impl PreviewProcessorSourceDefinitions {
    pub(crate) fn capture<T>(
        closure: &PreparedVisualFrameClosure<T>,
        policy: PreparedVisualChildCanvasPolicy,
        mut resolve: impl FnMut(SequenceId) -> Result<Arc<PreparedVisualProgram>, PreviewUnavailability>,
    ) -> Result<Option<Arc<Self>>, PreviewUnavailability> {
        let declared = closure
            .nodes()
            .iter()
            .map(|node| {
                declared_processor_sources(node.program(), &node.evaluation().plan().elements)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if declared.iter().all(Vec::is_empty)
            && !closure.nodes().iter().any(|node| {
                node.evaluation().plan().elements.iter().any(|element| {
                    runtime_clip_children(element).next().is_some()
                        || matches!(
                            element,
                            mondrian_renderer::TimelineRenderPlanElement::RegisteredTransition(_)
                        )
                })
            })
        {
            return Ok(None);
        }
        let mut definitions = Self {
            programs: HashMap::new(),
            domains: Vec::new(),
            policy,
        };
        for node in closure.nodes() {
            definitions.programs.insert(node.sequence_id(), Ok(node.program().clone()));
        }
        let mut pending = Vec::new();
        for (node, sources) in closure.nodes().iter().zip(declared) {
            for element in &node.evaluation().plan().elements {
                // Emitted nested Clip/endpoint plans already prove a raw child
                // dependency. Runtime Source access needs its frozen definitions
                // beyond the current child frame, as named Transitions do.
                for nested in runtime_clip_children(element) {
                    definitions.enqueue_child(
                        nested.sequence_id,
                        nested.color_processing,
                        node.color_context(),
                        node.instance_path().len().saturating_add(1),
                        &mut resolve,
                        &mut pending,
                    );
                }
            }
            for (_, content) in sources {
                if let ClipContent::NestedSequence { sequence_id, color_processing } = content {
                    definitions.enqueue_child(
                        *sequence_id,
                        *color_processing,
                        node.color_context(),
                        node.instance_path().len().saturating_add(1),
                        &mut resolve,
                        &mut pending,
                    );
                }
            }
        }
        // A physical recipe is shared across equivalent image domains, not
        // execution instances. Keep the shortest arrival depth: a deep first
        // path must not hide descendants reachable through a shorter path.
        let mut depths = HashMap::new();
        while let Some((domain, depth)) = pending.pop() {
            let key = (
                domain.program.sequence_id(),
                domain.resolution,
                domain.color.media_input(false),
                domain.color.media_input(true),
            );
            if depths.get(&key).is_some_and(|old| *old <= depth) {
                continue;
            }
            let first = depths.insert(key, depth).is_none();
            if first {
                definitions.domains.push(domain.clone());
            }
            if depth >= MAX_NESTED_SEQUENCE_RENDER_DEPTH {
                continue;
            }
            for (_, content) in runtime_source_clips(domain.program.schedule()) {
                if let ClipContent::NestedSequence { sequence_id, color_processing } = content {
                    definitions.enqueue_child(
                        *sequence_id,
                        *color_processing,
                        &domain.color,
                        depth.saturating_add(1),
                        &mut resolve,
                        &mut pending,
                    );
                }
            }
        }
        Ok(Some(Arc::new(definitions)))
    }

    fn enqueue_child(
        &mut self,
        id: SequenceId,
        processing: mondrian_core::timeline_data::NestedColorProcessing,
        parent: &ProgramColorContext,
        depth: usize,
        resolve: &mut impl FnMut(
            SequenceId,
        ) -> Result<Arc<PreparedVisualProgram>, PreviewUnavailability>,
        pending: &mut Vec<(SourceDomain, usize)>,
    ) {
        if depth > MAX_NESTED_SEQUENCE_RENDER_DEPTH {
            return;
        }
        let prepared = self.programs.entry(id).or_insert_with(|| resolve(id));
        if prepared.as_ref().is_ok_and(|program| program.sequence_id() != id) {
            *prepared = Err(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineEvaluation,
                "captured child resolver changed the original Sequence identity",
            ));
        }
        let Ok(program) = prepared else {
            return;
        };
        // Unused invalid children do not poison an otherwise valid Preview.
        // The canonical runtime builder reports that same failure on demand.
        let Ok(color) = program.nested_render_color_context(parent, processing) else {
            return;
        };
        let Ok(resolution) = self.policy.child_resolution(id, program.materialization_contract())
        else {
            return;
        };
        pending.push((
            SourceDomain { program: program.clone(), resolution, color },
            depth,
        ));
    }

    pub(super) fn program(
        &self,
        id: SequenceId,
    ) -> Result<Option<Arc<PreparedVisualProgram>>, String> {
        self.programs
            .get(&id)
            .map(|program| program.clone().map_err(|error| error.detail().to_owned()))
            .transpose()
    }

    pub(super) fn hash_frozen_domains(&self, hash: &mut impl Hasher) {
        // Definition order is stable; include source-free child Programs too.
        self.domains.len().hash(hash);
        for domain in &self.domains {
            domain.program.visual_author_fingerprint().hash(hash);
            domain.program.effect_registry_revision().hash(hash);
            domain.resolution.hash(hash);
            domain.color.media_input(false).hash(hash);
            domain.color.media_input(true).hash(hash);
        }
    }

    pub(super) fn validate_context<T>(
        &self,
        root: &PreparedVisualFrameNode<T>,
        context: &PreparedVisualFrameSourceContext,
    ) -> Result<(), String> {
        root.source_context()
            .validate_processor_input_descendant(context, self.policy, |id| self.program(id))
    }
}

impl PreviewTimelineProcessorSources<'_, '_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_runtime_child(
        &mut self,
        parent: &PreparedVisualFrameSourceContext,
        placement: mondrian_core::timeline_data::TimelineClipExecutionRef,
        source: &mondrian_renderer::TimelineTemporalSource,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let definitions = self
            .client
            .work
            .source_definitions
            .clone()
            .ok_or_else(|| unavailable("Preview child definitions were not captured".into()))?;
        let owner = authority.cancellation();
        let cancellation =
            owner.with_deadline(owner.deadline().map_or(deadline, |own| own.min(deadline)));
        let deadline = cancellation.deadline().unwrap_or(deadline);
        let mut closure = mondrian_renderer::prepare_nested_visual_frame_closure(
            parent,
            placement,
            source,
            PreparedVisualNestedSample::ProcessorInput,
            definitions.policy,
            |id| definitions.program(id),
            |program, position, resolution, _, normalized_scale| {
                let extent =
                    mondrian_effects::EffectFrameExtent::new(resolution.width, resolution.height);
                let frame = mondrian_renderer::prepare_timeline_frame_execution_uncached(
                    program,
                    mondrian_renderer::TimelineFrameExecutionRequest::new(
                        mondrian_renderer::TimelineEvaluationRequest::preview(
                            position,
                            normalized_scale,
                        ),
                        authority.generation(),
                        authority.continuity(),
                        extent,
                        extent.full_frame_roi(),
                        cancellation.clone(),
                    ),
                )
                .map_err(|error| error.to_string())?;
                Ok(mondrian_renderer::PreparedVisualFrameEvaluation::new(
                    frame,
                    (),
                ))
            },
        )
        .map_err(|error| unavailable(error.to_string()))?;
        // These are preparation values, not a new cache. The same original
        // source replies provide geometry and later finite source coverage.
        let mut ready = HashMap::new();
        let mut retained = 0usize;
        let mut producer_failure = None;
        let bound = closure.bind_temporal_media_image_domains(|node, input| {
            self.prepare_child_media_domain(
                node,
                input,
                &mut ready,
                &mut retained,
                deadline,
                admit,
                control,
            )
            .map_err(|error| {
                let reason = error.to_string();
                producer_failure = Some(error);
                mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                    clip_id: input.media().placement.clip_id,
                    reason,
                }
            })
        });
        if let Err(error) = bound {
            return Err(producer_failure.unwrap_or_else(|| unavailable(error.to_string())));
        }
        retained = retained
            .checked_add(
                ready
                    .capacity()
                    .checked_mul(std::mem::size_of::<(MediaPreviewKey, MediaPreviewFrame)>() * 2)
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        let mut title_ready: Vec<BasicTitleRasterFrame> = Vec::new();
        let bound = closure.bind_temporal_title_images(|node, input| {
            let held_metadata = title_ready
                .capacity()
                .checked_mul(std::mem::size_of::<BasicTitleRasterFrame>())
                .ok_or(
                    mondrian_renderer::TimelineTemporalPreparationError::SourceCoverageSizeOverflow,
                )?;
            let raw = self
                .client
                .fetch_title_wave(
                    input,
                    node.color_context().working_color_space(),
                    deadline,
                    &mut |bytes| {
                        admit(
                            retained
                                .checked_add(held_metadata)
                                .and_then(|held| held.checked_add(bytes))
                                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                        )
                    },
                    control,
                )
                .map_err(|error| {
                    let reason = error.to_string();
                    producer_failure = Some(error);
                    mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                        clip_id: input.title().placement.clip_id,
                        reason,
                    }
                })?;
            let next_retained = raw
                .iter()
                .try_fold(retained, |held, raster| {
                    held.checked_add(raster.retained_bytes())
                })
                .ok_or(
                    mondrian_renderer::TimelineTemporalPreparationError::SourceCoverageSizeOverflow,
                )?;
            let metadata = title_ready
                .len()
                .checked_add(raw.len())
                .and_then(|n| n.checked_add(raw.capacity()))
                .and_then(|n| n.checked_mul(std::mem::size_of::<BasicTitleRasterFrame>()))
                .and_then(|bytes| bytes.checked_add(next_retained))
                .ok_or(
                    mondrian_renderer::TimelineTemporalPreparationError::SourceCoverageSizeOverflow,
                )?;
            // Both transient reply arrays coexist here. Admit their backing
            // before growing the retained original-source inventory.
            admit(metadata).map_err(|error| {
                let reason = error.to_string();
                producer_failure = Some(error);
                mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                    clip_id: input.title().placement.clip_id,
                    reason,
                }
            })?;
            title_ready.try_reserve_exact(raw.len()).map_err(|error| {
                mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
                    clip_id: input.title().placement.clip_id,
                    reason: error.to_string(),
                }
            })?;
            retained = next_retained;
            title_ready.extend(raw.iter().cloned());
            Ok(raw)
        });
        if let Err(error) = bound {
            return Err(producer_failure.unwrap_or_else(|| unavailable(error.to_string())));
        }
        retained = retained
            .checked_add(
                title_ready
                    .capacity()
                    .checked_mul(std::mem::size_of::<BasicTitleRasterFrame>())
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )
            .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
        admit(retained)?;
        let mut prepare_admit = |bytes: usize| {
            admit(
                retained
                    .checked_add(bytes)
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )
        };
        self.prepare_child_source(
            &closure,
            closure.root(),
            placement,
            plan,
            &ready,
            &title_ready,
            authority,
            deadline,
            &mut prepare_admit,
            control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_child_media_domain(
        &mut self,
        node: &mondrian_renderer::PreparedVisualFrameNode<()>,
        input: &mondrian_renderer::PreparedTimelineTemporalMediaInput,
        ready: &mut HashMap<MediaPreviewKey, MediaPreviewFrame>,
        retained: &mut usize,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectFrameExtent,
            mondrian_core::ImageSampling,
        ),
        EffectTemporalExecutionError,
    > {
        let context = node.source_context();
        let plan = node
            .program()
            .clip_processor_input_plan(
                input.media().placement,
                node.evaluation().execution_request(),
            )
            .map_err(
                |error| mondrian_effects::EffectExecutionError::InputUnavailable {
                    reason: error.to_string(),
                },
            )?;
        self.prepare_temporal_media_domain(
            &context, &plan, input, ready, retained, deadline, admit, control,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_temporal_media_domain(
        &mut self,
        context: &PreparedVisualFrameSourceContext,
        plan: &PreparedTimelineClipInputPlan,
        input: &mondrian_renderer::PreparedTimelineTemporalMediaInput,
        ready: &mut HashMap<MediaPreviewKey, MediaPreviewFrame>,
        retained: &mut usize,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<
        (
            mondrian_effects::EffectFrameExtent,
            mondrian_core::ImageSampling,
        ),
        EffectTemporalExecutionError,
    > {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        let original = self.client.work.context_owner(self.node, context).map_err(unavailable)?;
        let mut keys = Vec::new();
        for (_, source) in input.source_samples() {
            let key = self
                .client
                .work
                .source_key_in_context(
                    original,
                    context,
                    plan,
                    source,
                    input.media().effect_graph.image_scale_requirement(),
                )
                .map_err(unavailable)?;
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let missing: Vec<_> =
            keys.iter().filter(|key| !ready.contains_key(*key)).cloned().collect();
        if !missing.is_empty() {
            let metadata = ready
                .len()
                .checked_add(missing.len())
                .and_then(|n| {
                    n.checked_mul(std::mem::size_of::<(MediaPreviewKey, MediaPreviewFrame)>() * 4)
                })
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
            admit(
                retained
                    .checked_add(metadata)
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
            )?;
            ready
                .try_reserve(missing.len())
                .map_err(|error| unavailable(error.to_string()))?;
            let frames = self.client.fetch(missing.clone(), Some(deadline), control)?;
            for (key, frame) in missing.into_iter().zip(frames) {
                *retained = retained
                    .checked_add(frame.reserved_cpu_bytes())
                    .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?;
                admit(
                    retained
                        .checked_add(metadata)
                        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
                )?;
                ready.insert(key, frame);
            }
        }
        let mut domain = None;
        for key in keys {
            let next = ready[&key].cpu_image_domain().ok_or_else(|| {
                unavailable("child temporal source has no original CPU image domain".into())
            })?;
            if domain.replace(next).is_some_and(|old| old != next) {
                return Err(unavailable(
                    "child temporal source image domains vary between samples".into(),
                ));
            }
        }
        domain.ok_or_else(|| unavailable("child temporal Media has no source samples".into()))
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_child_source(
        &mut self,
        closure: &PreparedVisualFrameClosure<()>,
        id: mondrian_renderer::PreparedVisualFrameNodeId,
        placement: mondrian_core::timeline_data::TimelineClipExecutionRef,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        ready: &HashMap<MediaPreviewKey, MediaPreviewFrame>,
        title_ready: &[BasicTitleRasterFrame],
        authority: &mondrian_renderer::TimelineFrameExecutionAuthority,
        deadline: Instant,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        let node = closure.node(id).ok_or_else(|| unavailable("missing canonical child node"))?;
        self.client
            .work
            .context_owner(self.node, &node.source_context())
            .map_err(|error| unavailable(&error))?;
        let input = mondrian_renderer::PreparedTimelineCompositeInput::prepare_frame(
            node,
            self.cpu.clone(),
            &mut |element, plan, temporal, admit, control| {
                if let Some(batch) = temporal
                    && matches!(
                        element,
                        mondrian_renderer::TimelineRenderPlanElement::NestedSequence(_)
                    )
                {
                    return mondrian_renderer::TimelineCompositeInputSource::temporal_nested(
                        closure,
                        node,
                        batch,
                        plan.clone(),
                        &mut |child, admit, control| {
                            self.prepare_child_source(
                                closure,
                                child,
                                batch.placement(),
                                plan,
                                ready,
                                title_ready,
                                authority,
                                deadline,
                                admit,
                                control,
                            )
                        },
                        admit,
                        control,
                    );
                }
                if let Some(batch) = temporal {
                    return self.prepare_child_temporal_source(
                        &node.source_context(),
                        element,
                        plan,
                        batch,
                        ready,
                        title_ready,
                        admit,
                        control,
                    );
                }
                if let mondrian_renderer::TimelineRenderPlanElement::NestedSequence(nested) =
                    element
                {
                    let child = node
                        .nested_child(nested.placement, PreparedVisualNestedSample::Current)
                        .ok_or_else(|| unavailable("missing canonical descendant binding"))?;
                    self.prepare_child_source(
                        closure,
                        child,
                        nested.placement,
                        plan,
                        ready,
                        title_ready,
                        authority,
                        deadline,
                        admit,
                        control,
                    )
                } else {
                    self.prepare_element(
                        &node.source_context(),
                        element,
                        plan,
                        authority,
                        deadline,
                        admit,
                        control,
                    )
                }
            },
            admit,
            control,
        )?;
        mondrian_renderer::TimelineCompositeInputSource::deferred(
            placement,
            input,
            node.color_context().clone(),
            node.author_resolution(),
            [1., 0., 0., 0., 1., 0.],
            Some(plan.clone()),
            admit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_child_temporal_source(
        &mut self,
        context: &PreparedVisualFrameSourceContext,
        element: &mondrian_renderer::TimelineRenderPlanElement,
        plan: &Arc<PreparedTimelineClipInputPlan>,
        batch: &TimelineTemporalDemandBatch,
        ready: &HashMap<MediaPreviewKey, MediaPreviewFrame>,
        title_ready: &[BasicTitleRasterFrame],
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<mondrian_renderer::TimelineCompositeInputSource, EffectTemporalExecutionError> {
        let unavailable = |reason: &str| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() }
                .into()
        };
        if matches!(
            element,
            mondrian_renderer::TimelineRenderPlanElement::BasicTitle(_)
        ) {
            return self.prepare_title_source(context, plan, batch, title_ready, admit, control);
        }
        let (source_authoring, affine) = match element {
            mondrian_renderer::TimelineRenderPlanElement::Media(_) => {
                let mut geometry = None;
                for demand in batch.source_demands() {
                    let key = self
                        .client
                        .work
                        .source_key_for_plan(
                            self.node,
                            plan,
                            &demand.source,
                            batch.graph().image_scale_requirement(),
                        )
                        .map_err(|error| unavailable(&error))?;
                    let frame = ready
                        .get(&key)
                        .ok_or_else(|| unavailable("missing original temporal source value"))?;
                    let next = (frame.logical_resolution(), frame.source_to_display_affine());
                    if geometry.replace(next).is_some_and(|old| old != next) {
                        return Err(unavailable(
                            "child temporal source picture mappings vary between samples",
                        ));
                    }
                }
                geometry.unwrap_or((
                    context.materialization_contract().author_resolution(),
                    [1., 0., 0., 0., 1., 0.],
                ))
            }
            mondrian_renderer::TimelineRenderPlanElement::SolidColor(_) => (
                context.materialization_contract().author_resolution(),
                [1., 0., 0., 0., 1., 0.],
            ),
            _ => {
                return Err(unavailable(
                    "temporal child source has no admitted image producer",
                ))
            }
        };
        let frames = self.resolve_in_node(
            plan,
            batch,
            None,
            context.color_context().working_color_space(),
            Some(ready),
            admit,
            control,
        )?;
        mondrian_renderer::TimelineCompositeInputSource::temporal(
            batch,
            frames,
            plan.clone(),
            context.color_context().clone(),
            source_authoring,
            affine,
            admit,
        )
    }
}
