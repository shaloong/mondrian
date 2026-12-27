//! Freeze named input sources for the existing ordered compositor.

use super::*;
use crate::{PreparedTimelineClipInputPlan, PreparedVisualFrameNode, TimelineRenderPlanElement};
use mondrian_effects::{
    EffectFrameExtent, EffectProcessorControl, EffectProcessorInputImage,
    EffectProcessorInputRequest, EffectProcessorNamedInputBinding, EffectTemporalExecutionError,
    PreparedEffectProcessorInput,
};

fn unavailable(reason: impl std::fmt::Display) -> EffectTemporalExecutionError {
    EffectExecutionError::InputUnavailable { reason: reason.to_string() }.into()
}

fn add(left: usize, right: usize) -> Result<usize, EffectTemporalExecutionError> {
    left.checked_add(right)
        .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)
}

type SourceResolver<'a> = dyn FnMut(
        &TimelineRenderPlanElement,
        &Arc<PreparedTimelineClipInputPlan>,
        Option<&crate::TimelineTemporalDemandBatch>,
        &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        &mut EffectProcessorControl<'_>,
    ) -> Result<TimelineCompositeInputSource, EffectTemporalExecutionError>
    + 'a;

impl PreparedTimelineCompositeInput {
    /// Freeze the original Adjustment's ordered canvas at the supplied Sequence
    /// time. The active pass supplies the raster contract and initialization.
    /// The retained work may execute only while that same pass is waiting.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_adjustment_backdrop(
        node: &crate::PreparedVisualFrameSourceContext,
        scope: &Arc<PreparedTimelineClipInputPlan>,
        image: EffectProcessorInputImage,
        deadline: std::time::Instant,
        cpu: TimelineCpuVisualExecutionLease,
        resolve: &mut SourceResolver<'_>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if std::time::Instant::now() >= deadline {
            return Err(EffectTemporalExecutionError::Canceled);
        }
        let owner = node.execution_request();
        let canvas = control
            .input_scope_raster(scope)
            .ok_or_else(|| unavailable("historical backdrop has no active Adjustment canvas"))?;
        if !scope.belongs_to_frame(node.program(), owner)
            || image.extent != canvas.extent()
            || image.sampling != canvas.sampling()
            || image.format != canvas.format()
            || image.roi != image.extent.full_frame_roi()
            || image.origin != [0, 0]
            || image.support != mondrian_effects::EffectProcessorInputSupport::Raster
        {
            return Err(unavailable(
                "historical backdrop changed its original Adjustment canvas",
            ));
        }
        let elements = crate::timeline_render_plan::compile_prepared_adjustment_backdrop(
            node.program(),
            scope.placement(),
            image.time,
            owner.evaluation().position.time_base,
        )
        .map_err(unavailable)?;
        let mut work =
            Self::freeze_elements(node, image, elements, &[], cpu, resolve, admit, control)?;
        work.adjustment_scope = Some(Arc::downgrade(scope));
        PreparedEffectProcessorInput::from_work(work, admit)
    }

    /// Freeze one original endpoint (`Some(slot)`) or historical lower stack
    /// (`None`). The caller's producer resolves raw images only; returned work
    /// runs Clip/Track FX on the restored original bank and CPU lease.
    ///
    /// Complete Timeline inputs explicitly produce associated scene-linear
    /// Float32. This representation retains HDR, unbounded alpha and emission;
    /// it is independent of both native output staging and raw source format.
    /// Empty ROI queries return the same canvas/representation without compiling
    /// endpoint values, resolving sources, or running DSP.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_transition<T>(
        node: &PreparedVisualFrameNode<T>,
        binding: &EffectProcessorNamedInputBinding,
        slot: Option<u16>,
        request: EffectProcessorInputRequest,
        cpu: TimelineCpuVisualExecutionLease,
        resolve: &mut SourceResolver<'_>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        Self::prepare_transition_from_context(
            &node.source_context(),
            binding,
            slot,
            request,
            cpu,
            resolve,
            admit,
            control,
        )
    }

    /// The same original producer preparation from a retained frame descriptor.
    /// No evaluated plan, mutable Session or independently executing owner is
    /// retained by the descriptor. All source loans and DSP follow the same path.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_transition_from_context(
        node: &crate::PreparedVisualFrameSourceContext,
        binding: &EffectProcessorNamedInputBinding,
        slot: Option<u16>,
        request: EffectProcessorInputRequest,
        cpu: TimelineCpuVisualExecutionLease,
        resolve: &mut SourceResolver<'_>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if std::time::Instant::now() >= request.deadline {
            return Err(EffectTemporalExecutionError::Canceled);
        }
        node.program().validate_transition_input_binding(binding).map_err(unavailable)?;
        let scope = control
            .input_scope::<TimelineTransitionInputScope>()
            .ok_or_else(|| unavailable("named input lost its original invocation"))?;
        let backdrop = scope.backdrop(binding, scope.sequence_time())?;
        let owner = node.execution_request();
        if slot.is_some_and(|slot| slot >= 2)
            || scope.working_color_space() != node.color_context().working_color_space()
            || request.frame_extent != backdrop.extent()
            || request.sampling != backdrop.sampling()
            || request.frame_extent != owner.frame_extent()
            || request.sampling
                != node
                    .materialization_contract()
                    .image_sampling(node.execution_resolution())
                    .map_err(unavailable)?
        {
            return Err(unavailable(
                "named input changed the original canvas, sampling or slot",
            ));
        }
        let image = EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: request.time,
            extent: backdrop.extent(),
            sampling: backdrop.sampling(),
            format: scene_linear_float_format(ColorFrameAlpha::PremultipliedFloat),
            roi: request.region.pixel_roi(backdrop.extent(), [0, 0])?,
            origin: [0, 0],
        };
        let grid = owner.evaluation().position.time_base;
        let elements = if image.roi.is_empty() {
            Vec::new()
        } else if let Some(slot) = slot {
            let placement = node
                .program()
                .transition_input_placement_at(binding, slot, request.time)
                .map_err(unavailable)?;
            match crate::evaluate_prepared_transition_endpoint_uncached(
                node.program(),
                placement,
                request.time,
                grid,
            )
            .map_err(unavailable)?
            {
                crate::TimelineTransitionInputPlan::Transparent => Vec::new(),
                crate::TimelineTransitionInputPlan::Media(p) => {
                    vec![TimelineRenderPlanElement::Media(p)]
                }
                crate::TimelineTransitionInputPlan::SolidColor(p) => {
                    vec![TimelineRenderPlanElement::SolidColor(p)]
                }
                crate::TimelineTransitionInputPlan::BasicTitle(p) => {
                    vec![TimelineRenderPlanElement::BasicTitle(p)]
                }
                crate::TimelineTransitionInputPlan::NestedSequence(p) => {
                    vec![TimelineRenderPlanElement::NestedSequence(p)]
                }
            }
        } else {
            crate::evaluate_prepared_registered_transition_backdrop_uncached(
                node.program(),
                binding,
                request.time,
                grid,
            )
            .map_err(unavailable)?
        };
        let mut work =
            Self::freeze_elements(node, image, elements, &[], cpu, resolve, admit, control)?;
        if let Some(slot) = slot {
            work = work.with_transition_backdrop(binding, slot, scope)?;
        }
        PreparedEffectProcessorInput::from_work(work, admit)
    }

    /// Freeze one complete canonical frame as a present image. Pixel work uses
    /// the same ordered compositor after the source loan has returned.
    /// Media geometry must already be bound. Every extracted batch is passed
    /// to `resolve` and requires a `TimelineCompositeInputSource::temporal`
    /// result; raw pixels cannot silently replace its unexecuted graph.
    pub fn prepare_frame<T>(
        node: &PreparedVisualFrameNode<T>,
        cpu: TimelineCpuVisualExecutionLease,
        resolve: &mut SourceResolver<'_>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        if node.evaluation().has_unbound_temporal_sources() {
            return Err(unavailable(
                "runtime frame has unresolved preplanned temporal values",
            ));
        }
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let resolution = node.execution_resolution();
        let extent = EffectFrameExtent::new(resolution.width, resolution.height);
        let image = EffectProcessorInputImage {
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            time: node.time(),
            extent,
            sampling: node
                .materialization_contract()
                .image_sampling(resolution)
                .map_err(unavailable)?,
            format: scene_linear_float_format(ColorFrameAlpha::PremultipliedFloat),
            roi: extent.full_frame_roi(),
            origin: [0, 0],
        };
        let work = Self::freeze_elements(
            &node.source_context(),
            image,
            node.evaluation().plan().elements.clone(),
            node.evaluation().temporal_batches(),
            cpu,
            resolve,
            admit,
            control,
        )?;
        PreparedEffectProcessorInput::from_work(work, admit)
    }

    #[allow(clippy::too_many_arguments)]
    fn freeze_elements(
        node: &crate::PreparedVisualFrameSourceContext,
        image: EffectProcessorInputImage,
        mut elements: Vec<TimelineRenderPlanElement>,
        temporal_batches: &[crate::TimelineTemporalDemandBatch],
        cpu: TimelineCpuVisualExecutionLease,
        resolve: &mut SourceResolver<'_>,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Self, EffectTemporalExecutionError> {
        let owner = node.execution_request();
        let grid = owner.evaluation().position.time_base;
        let mut held = add(
            add(
                std::mem::size_of::<Self>(),
                std::mem::size_of::<crate::PreparedVisualFrameSourceContext>()
                    + 2 * std::mem::size_of::<usize>(),
            )?,
            elements
                .capacity()
                .checked_mul(std::mem::size_of::<TimelineRenderPlanElement>())
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
        )?;
        admit(held)?;
        let context = Arc::new(node.clone());
        let source_count = elements.iter().try_fold(0usize, |count, element| {
            add(
                count,
                match element {
                    TimelineRenderPlanElement::Media(_)
                    | TimelineRenderPlanElement::SolidColor(_)
                    | TimelineRenderPlanElement::BasicTitle(_)
                    | TimelineRenderPlanElement::NestedSequence(_) => 1,
                    TimelineRenderPlanElement::Adjustment(p) => {
                        usize::from(p.effect_graph.requires_processor_input_service())
                    }
                    TimelineRenderPlanElement::CrossDissolve(p) => [&p.left, &p.right]
                        .into_iter()
                        .filter(|p| !matches!(p, crate::TimelineTransitionInputPlan::Transparent))
                        .count(),
                    _ => 0,
                },
            )
        })?;
        held = add(
            held,
            source_count
                .checked_mul(std::mem::size_of::<TimelineCompositeInputSource>())
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
        )?;
        admit(held)?;
        let mut sources = Vec::with_capacity(source_count);
        held = add(
            held,
            sources
                .capacity()
                .saturating_sub(source_count)
                .checked_mul(std::mem::size_of::<TimelineCompositeInputSource>())
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
        )?;
        admit(held)?;
        let mut temporal_count = 0usize;
        let mut freeze =
            |element: &TimelineRenderPlanElement| -> Result<(), EffectTemporalExecutionError> {
                let (placement, graph) = match element {
                    TimelineRenderPlanElement::Media(p) => (p.placement, &p.effect_graph),
                    TimelineRenderPlanElement::SolidColor(p) => (p.placement, &p.effect_graph),
                    TimelineRenderPlanElement::BasicTitle(p) => (p.placement, &p.effect_graph),
                    TimelineRenderPlanElement::NestedSequence(p) => (p.placement, &p.effect_graph),
                    TimelineRenderPlanElement::Adjustment(p)
                        if p.effect_graph.requires_processor_input_service() =>
                    {
                        (p.placement, &p.effect_graph)
                    }
                    _ => return Ok(()),
                };
                let temporal = temporal_batches.iter().find(|batch| batch.placement() == placement);
                let requires_source = node
                    .program()
                    .clip_requires_source_image(placement, graph)
                    .map_err(unavailable)?;
                let needs_plan = temporal.is_some()
                    || graph.requires_processor_input_service()
                    || (requires_source
                        && !matches!(element, TimelineRenderPlanElement::SolidColor(_)));
                let scope_bytes = if needs_plan {
                    std::mem::size_of::<PreparedTimelineClipInputPlan>()
                        + 2 * std::mem::size_of::<usize>()
                } else {
                    0
                };
                let next = add(held, scope_bytes)?;
                admit(next)?;
                let plan = if needs_plan {
                    Some(Arc::new(
                        node.program()
                            .clip_processor_input_plan_at(placement, owner, image.time)
                            .map_err(unavailable)?
                            .with_source_context(context.clone()),
                    ))
                } else {
                    None
                };
                let processor_input_plan = graph
                    .requires_processor_input_service()
                    .then(|| plan.as_ref().expect("admitted native Clip scope").clone());
                let source = if let Some(batch) = temporal {
                    temporal_count += 1;
                    let mut source_admit = |bytes| admit(add(next, bytes)?);
                    let source = resolve(
                        element,
                        plan.as_ref().expect("admitted temporal Clip scope"),
                        Some(batch),
                        &mut source_admit,
                        control,
                    )?;
                    if !source.completes_temporal_batch() {
                        return Err(unavailable(
                            "temporal batch source was not prepared as temporal work",
                        ));
                    }
                    source
                } else if matches!(element, TimelineRenderPlanElement::Adjustment(_)) {
                    TimelineCompositeInputSource::Adjustment {
                        placement,
                        processor_input_plan: processor_input_plan.expect("admitted pass scope"),
                    }
                } else if matches!(element, TimelineRenderPlanElement::SolidColor(_)) {
                    TimelineCompositeInputSource::SolidColor { placement, processor_input_plan }
                } else if !requires_source {
                    TimelineCompositeInputSource::Generated { placement, processor_input_plan }
                } else {
                    let mut source_admit = |bytes| admit(add(next, bytes)?);
                    resolve(
                        element,
                        plan.as_ref().expect("admitted pixel source scope"),
                        None,
                        &mut source_admit,
                        control,
                    )?
                };
                let pixels = source.producer_backing_bytes()?;
                held = add(next, pixels)?;
                admit(held)?;
                sources.push(source);
                Ok(())
            };
        for element in &elements {
            if let TimelineRenderPlanElement::CrossDissolve(p) = element {
                for endpoint in [&p.left, &p.right] {
                    match endpoint {
                        crate::TimelineTransitionInputPlan::Transparent => {}
                        crate::TimelineTransitionInputPlan::Media(p) => {
                            freeze(&TimelineRenderPlanElement::Media(p.clone()))?
                        }
                        crate::TimelineTransitionInputPlan::SolidColor(p) => {
                            freeze(&TimelineRenderPlanElement::SolidColor(p.clone()))?
                        }
                        crate::TimelineTransitionInputPlan::BasicTitle(p) => {
                            freeze(&TimelineRenderPlanElement::BasicTitle(p.clone()))?
                        }
                        crate::TimelineTransitionInputPlan::NestedSequence(p) => {
                            freeze(&TimelineRenderPlanElement::NestedSequence(p.clone()))?
                        }
                    }
                }
            } else {
                freeze(element)?;
            }
        }
        if temporal_count != temporal_batches.len() {
            return Err(unavailable(
                "complete frame did not consume every original temporal batch",
            ));
        }
        for source in &sources {
            if let Some(placement) = source.completed_temporal_placement() {
                let identity =
                    mondrian_effects::identity_compiled_effect_graph().ok_or_else(|| {
                        unavailable("complete temporal input lost the canonical identity graph")
                    })?;
                crate::timeline_temporal::replace_effect_graph(&mut elements, placement, identity)
                    .map_err(unavailable)?;
            }
        }
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        let work = Self::prepare(
            image,
            crate::prepared_visual_program::visual_frame_seed(image.time, grid),
            elements,
            sources,
            node.author_resolution(),
            node.color_context().working_color_space(),
            cpu,
        )?;
        work.with_source_context(context)
    }
}
