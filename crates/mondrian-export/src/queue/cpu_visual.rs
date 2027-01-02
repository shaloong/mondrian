use super::*;

pub(super) fn render_prepared_visual_node_into(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    mut target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    if context.cancellation.is_canceled() {
        return Err("export visual execution canceled".to_owned());
    }
    let closure = inputs.closure();
    let node = inputs.node();
    let node_id = node.id();
    let materialization = node.materialization_contract();
    let author_resolution = materialization.author_resolution();
    let resolution = node.execution_resolution();
    let color_context = node.color_context().clone();
    let Resolution { width, height } = resolution;
    if node.clip_effect_input().is_some() {
        let SequenceRenderTarget::Working(output) = &mut target else {
            return Err("historical Clip input needs a working raster target".into());
        };
        **output = Some(render_export_clip_effect_input(context, inputs)?);
        return Ok(());
    }
    let media_dependencies = context.media;

    let frame_contract = context.delivery_pixels.frame;
    if let SequenceRenderTarget::Deliverable(canvas) = &mut target {
        frame_contract
            .prepare_canvas(canvas, width, height)
            .map_err(|error| error.to_string())?;
    }

    let render_plan = node.evaluation().plan();
    if render_plan.is_empty() {
        finish_empty_sequence_target(
            &mut target,
            frame_contract,
            width,
            height,
            color_context.working_color_space(),
            materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            context.alpha_mode,
        );
        return Ok(());
    }
    let temporal_batches = node.evaluation().temporal_batches();
    let heterogeneous = &node.evaluation().payload().heterogeneous;
    let decode_limit = context.visual_session.cpu_media_decode_limit(resolution);

    let mut decode_cache = HashMap::<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>::with_capacity(
        render_plan.len().saturating_mul(2),
    );
    let temporal_generation = context.visual_session.effect_execution_generation;
    context
        .visual_session
        .composite_scratch
        .bind_effect_execution_generation(temporal_generation);
    let temporal_layers =
        resolve_export_temporal_batches(context, inputs, temporal_batches, &mut decode_cache)?;
    let mut decoded_media =
        std::iter::repeat_with(|| None).take(render_plan.len()).collect::<Vec<_>>();
    let mut nested_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<CpuColorFrame>>>();
    let mut title_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<ResolvedExportTitle>>>();
    let mut transition_inputs = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<(ResolvedExportTransitionInput, ResolvedExportTransitionInput)>>>();

    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Media(media) => {
                if !temporal_layers.contains_key(&media.placement) {
                    decoded_media[index] = Some(decode_export_media_plan(
                        media_dependencies,
                        media,
                        export_cpu_media_limit(node, index, decode_limit),
                        &color_context,
                        &mut decode_cache,
                        context.input_color_counts.as_deref_mut(),
                        context.stage_diagnostics.as_deref_mut(),
                        context.visual_session,
                        context.cancellation,
                        ExportDecodedSourceRoute::CpuWorking,
                    )?);
                }
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                title_media[index] = Some(
                    if let Some(temporal) = temporal_layers.get(&title.placement) {
                        ResolvedExportTitle {
                            frame: temporal.frame.clone(),
                            source_geometry: None,
                            transform: project_export_picture_affine(
                                title.transform,
                                temporal.source_to_display_affine,
                                temporal.source_resolution,
                                decoded_frame_resolution(&temporal.frame),
                                author_resolution,
                                resolution,
                                "temporal title",
                            )?,
                        }
                    } else {
                        render_export_basic_title_plan(
                            context.visual_session,
                            materialization,
                            title,
                            width,
                            height,
                            color_context.working_color_space(),
                        )?
                    },
                );
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                let left = resolve_export_transition_input(
                    context,
                    inputs,
                    materialization,
                    &transition.left,
                    resolution,
                    &color_context,
                    &mut decode_cache,
                    &temporal_layers,
                )?;
                let right = resolve_export_transition_input(
                    context,
                    inputs,
                    materialization,
                    &transition.right,
                    resolution,
                    &color_context,
                    &mut decode_cache,
                    &temporal_layers,
                )?;
                transition_inputs[index] = Some((left, right));
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::NestedSequence(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }

    for (index, element) in render_plan.elements.iter().enumerate() {
        let TimelineRenderPlanElement::NestedSequence(nested) = element else {
            continue;
        };
        if !temporal_layers.contains_key(&nested.placement) {
            nested_media[index] = Some(
                prepared_export_nested_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?
                .clone(),
            );
        }
    }

    let mut heterogeneous_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<CpuColorFrame>>>();
    for route in heterogeneous {
        let element = render_plan.elements.get(route.element_index).ok_or_else(|| {
            format!(
                "heterogeneous route references missing render-plan element {}",
                route.element_index
            )
        })?;
        let input = match element {
            TimelineRenderPlanElement::Media(media) => {
                if let Some(temporal) = temporal_layers.get(&media.placement) {
                    HeterogeneousCpuPrefixSource::working_frame(temporal.frame.clone())
                } else {
                    HeterogeneousCpuPrefixSource::working_frame(
                        decoded_media[route.element_index]
                            .as_ref()
                            .ok_or_else(|| {
                                "heterogeneous media plan was not resolved before Effect execution"
                                    .to_owned()
                            })?
                            .cpu_frame()?
                            .clone(),
                    )
                }
            }
            TimelineRenderPlanElement::BasicTitle(_) => {
                HeterogeneousCpuPrefixSource::working_frame(
                    title_media[route.element_index]
                        .as_ref()
                        .ok_or_else(|| {
                            "heterogeneous Basic Title was not resolved before Effect execution"
                                .to_owned()
                        })?
                        .frame
                        .clone(),
                )
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                if let Some(temporal) = temporal_layers.get(&nested.placement) {
                    HeterogeneousCpuPrefixSource::working_frame(temporal.frame.clone())
                } else {
                    HeterogeneousCpuPrefixSource::working_frame(
                        nested_media[route.element_index].as_ref().ok_or_else(|| {
                            "heterogeneous nested Sequence was not resolved before Effect execution"
                                .to_owned()
                        })?.clone(),
                    )
                }
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                HeterogeneousCpuPrefixSource::solid_color(
                    route.route.frame_extent(),
                    materialization
                        .image_sampling(Resolution {
                            width: route.route.frame_extent().width(),
                            height: route.route.frame_extent().height(),
                        })
                        .map_err(|error| error.to_string())?,
                    solid.color,
                )
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::CrossDissolve(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {
                return Err(format!(
                    "unsupported heterogeneous route escaped preflight at {}",
                    route.placement.label()
                ));
            }
        };
        let cpu = context.visual_session.composite_scratch.cpu_visual_execution_lease();
        let mut sources = ExportProcessorSources::new(
            node.evaluation().execution_request(),
            &cpu,
            context.media,
            &color_context,
            &decode_cache,
            context.input_color_counts.as_deref_mut(),
            context.stage_diagnostics.as_deref_mut(),
        );
        let output = context
            .visual_session
            .execute_heterogeneous_element_with_sources(
                route,
                input,
                color_context.working_color_space(),
                context.cancellation,
                Some(&mut sources),
            )
            .map_err(|error| error.to_string())?;
        let slot = heterogeneous_media.get_mut(route.element_index).ok_or_else(|| {
            format!(
                "heterogeneous output references missing render-plan element {}",
                route.element_index
            )
        })?;
        *slot = Some(output);
    }

    let mut composite_elements = Vec::with_capacity(render_plan.len());
    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                composite_elements.push(TimelineCompositeElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: processor_sources::clip_input_plan(
                            node.program(),
                            node.evaluation().execution_request(),
                            adjustment.placement,
                            &adjustment.effect_graph,
                        )?,
                        effect_graph: adjustment.effect_graph.clone(),
                        opacity: adjustment.opacity,
                        blend_policy: adjustment.blend_policy,
                        frame_seed: adjustment.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => {
                composite_elements.push(TimelineCompositeElement::Adjustment(
                    TimelineAdjustmentLayer {
                        processor_input_plan: None,
                        effect_graph: grade.effect_graph.clone(),
                        opacity: 1.0,
                        blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                        frame_seed: grade.frame_seed,
                    },
                ));
            }
            TimelineRenderPlanElement::Media(media) => {
                let (resolved_frame, source_resolution, source_to_display_affine) =
                    if let Some(temporal) = temporal_layers.get(&media.placement) {
                        (
                            &temporal.frame,
                            temporal.source_resolution,
                            temporal.source_to_display_affine,
                        )
                    } else {
                        let decoded = decoded_media[index].as_ref().ok_or_else(|| {
                            "media plan was not resolved before compositing".to_owned()
                        })?;
                        (
                            decoded.cpu_frame()?,
                            decoded.source_resolution,
                            decoded.picture_geometry.source_to_display_affine(),
                        )
                    };
                let frame = heterogeneous_media[index].as_ref().unwrap_or(resolved_frame);
                let transform = project_export_picture_affine(
                    media.transform,
                    source_to_display_affine,
                    source_resolution,
                    decoded_frame_resolution(frame),
                    author_resolution,
                    resolution,
                    "media",
                )?;
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_graph: media.effect_graph.clone(),
                    frame_seed: media.frame_seed,
                    processor_input_plan: processor_sources::clip_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        media.placement,
                        &media.effect_graph,
                    )?,
                }));
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let resolved = title_media[index].as_ref().ok_or_else(|| {
                    "Basic Title plan was not resolved before compositing".to_owned()
                })?;
                let frame = heterogeneous_media[index].as_ref().unwrap_or(&resolved.frame);
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform: resolved.transform,
                    effect_graph: title.effect_graph.clone(),
                    frame_seed: title.frame_seed,
                    processor_input_plan: processor_sources::title_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        title.placement,
                        &title.effect_graph,
                        resolved.source_geometry,
                    )?,
                }));
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                let (resolved_frame, source_resolution) =
                    if let Some(temporal) = temporal_layers.get(&nested.placement) {
                        (&temporal.frame, temporal.source_resolution)
                    } else {
                        let frame = nested_media[index].as_ref().ok_or_else(|| {
                            "nested-Sequence plan was not resolved before compositing".to_owned()
                        })?;
                        let child_id = export_nested_child(
                            closure,
                            node_id,
                            nested.placement,
                            PreparedVisualNestedSample::Current,
                        )?;
                        let source_resolution =
                            export_visual_node(closure, child_id)?.author_resolution();
                        (frame, source_resolution)
                    };
                let frame = heterogeneous_media[index].as_ref().unwrap_or(resolved_frame);
                let transform = project_export_affine(
                    nested.transform,
                    source_resolution,
                    decoded_frame_resolution(frame),
                    author_resolution,
                    resolution,
                    "nested Sequence",
                )?;
                composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                    frame,
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    effect_graph: nested.effect_graph.clone(),
                    frame_seed: nested.frame_seed,
                    processor_input_plan: processor_sources::clip_input_plan(
                        node.program(),
                        node.evaluation().execution_request(),
                        nested.placement,
                        &nested.effect_graph,
                    )?,
                }));
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                let transform = project_export_affine(
                    solid.transform,
                    author_resolution,
                    resolution,
                    author_resolution,
                    resolution,
                    "solid color",
                )?;
                let materialized = heterogeneous_media[index]
                    .as_ref()
                    .or_else(|| temporal_layers.get(&solid.placement).map(|layer| &layer.frame));
                if let Some(frame) = materialized {
                    composite_elements.push(TimelineCompositeElement::Media(TimelineMediaLayer {
                        frame,
                        opacity: solid.opacity,
                        blend_mode: solid.blend_mode,
                        transform,
                        effect_graph: solid.effect_graph.clone(),
                        frame_seed: solid.frame_seed,

                        processor_input_plan: processor_sources::clip_input_plan(
                            node.program(),
                            node.evaluation().execution_request(),
                            solid.placement,
                            &solid.effect_graph,
                        )?,
                    }));
                } else {
                    composite_elements.push(TimelineCompositeElement::SolidColor(
                        TimelineSolidColorLayer {
                            color: solid.color,
                            opacity: solid.opacity,
                            blend_mode: solid.blend_mode,
                            transform,
                            effect_graph: solid.effect_graph.clone(),
                            frame_seed: solid.frame_seed,

                            processor_input_plan: processor_sources::clip_input_plan(
                                node.program(),
                                node.evaluation().execution_request(),
                                solid.placement,
                                &solid.effect_graph,
                            )?,
                        },
                    ));
                }
            }
            TimelineRenderPlanElement::RegisteredTransition(plan) => {
                composite_elements.push(TimelineCompositeElement::RegisteredTransition(
                    plan.composite_layer(plan.output_alpha()),
                ));
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                let Some((left, right)) = transition_inputs[index].as_ref() else {
                    return Err("Cross Dissolve inputs were not resolved".to_owned());
                };
                composite_elements.push(TimelineCompositeElement::CrossDissolve(
                    TimelineCrossDissolveLayer {
                        left: lower_export_transition_input(
                            closure,
                            node_id,
                            materialization,
                            resolution,
                            &transition.left,
                            left,
                        )?,
                        right: lower_export_transition_input(
                            closure,
                            node_id,
                            materialization,
                            resolution,
                            &transition.right,
                            right,
                        )?,
                        progress: transition.progress as f32,
                    },
                ));
            }
        }
    }

    if composite_elements.is_empty() {
        finish_empty_sequence_target(
            &mut target,
            frame_contract,
            width,
            height,
            color_context.working_color_space(),
            materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            context.alpha_mode,
        );
        return Ok(());
    }

    let effect_execution_generation = context.visual_session.effect_execution_generation;
    context
        .visual_session
        .composite_scratch
        .bind_effect_execution_generation(effect_execution_generation);
    let composite_options = if matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    ) && context.alpha_mode == ExportAlphaMode::FlattenBlack
    {
        TimelineCompositeOptions::opaque_black()
    } else {
        TimelineCompositeOptions::default()
    };
    let mut checkpoint = || {
        context
            .cancellation
            .is_canceled()
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
    if context.visual_session.composite_scratch.has_sequential_render()
        && let Some(scope) = node.sequential_render_scope()
    {
        control.bind_sequential_scope(scope);
    }
    let sampling = materialization.image_sampling(resolution).map_err(|error| error.to_string())?;
    let auxiliary_rasters = auxiliary::prepare_rasters(
        inputs,
        &composite_elements,
        (EffectFrameExtent::new(width, height), sampling),
        context,
        &mut decode_cache,
        &mut control,
    )?;
    let auxiliary_inputs = auxiliary_rasters
        .iter()
        .map(auxiliary::RegisteredInputs::inputs)
        .collect::<Vec<_>>();
    let auxiliary_sets = auxiliary_rasters
        .iter()
        .zip(&auxiliary_inputs)
        .map(|(set, inputs)| {
            mondrian_renderer::TimelineAuxiliaryInputs::new(&set.graph, set.primary, inputs)
                .for_occurrence(set.index, set.side)
        })
        .collect::<Vec<_>>();
    let rendered = {
        let cpu = context.visual_session.composite_scratch.cpu_visual_execution_lease();
        let mut sources = ExportProcessorSources::new(
            node.evaluation().execution_request(),
            &cpu,
            context.media,
            &color_context,
            &decode_cache,
            context.input_color_counts.as_deref_mut(),
            context.stage_diagnostics.as_deref_mut(),
        );
        sources
            .retain_temporal_working_sources(&mut context.visual_session.temporal_working_sources);
        let authority = sources.authority.clone();
        let mut sources = processor_sources::ExportTimelineProcessorSources {
            sources: &mut sources,
            visual: &context.visual_session.prepared_visual,
            decode: &mut context.visual_session.decode_context,
            titles: &mut context.visual_session.title_rasterizer,
            node,
            cpu,
        };
        let mut inputs = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
            authority,
            &mut sources,
        );
        mondrian_renderer::composite_timeline_elements_color_frame_with_inputs(
            width,
            height,
            &composite_elements,
            composite_options,
            TimelineEffectColorRuntime::new(
                color_context.engine(),
                color_context.working_color_space(),
                sampling,
            )
            .with_auxiliary_inputs(&auxiliary_sets),
            &mut context.visual_session.composite_scratch,
            &mut control,
            Some(&mut inputs),
        )
    }
    .map_err(|error| format!("timeline composite failed: {error}"))?;
    if let Some(diagnostics) = context.composite_diagnostics.as_deref_mut() {
        diagnostics.accumulate(rendered.diagnostics);
    }
    if rendered.diagnostics.uses_legacy_rgba8() {
        let breakdown = rendered.diagnostics.legacy_breakdown();
        return Err(format!(
            "final export working composite failed closed; renderer selected the legacy RGBA8 route (media_effect={}, solid_effect={}, adjustment_effect={}, other={})",
            breakdown.media_effect,
            breakdown.solid_effect,
            breakdown.adjustment_effect,
            breakdown
                .total()
                .saturating_sub(breakdown.media_effect)
                .saturating_sub(breakdown.solid_effect)
                .saturating_sub(breakdown.adjustment_effect),
        ));
    }

    // A processor can fetch history after we prepare its current input.
    // Count the composite's use of that input last, or admitting the next
    // picture can evict exactly what its processor will ask for.
    let sources = &mut context.visual_session.temporal_working_sources;
    if sources.retained.len() > 1 {
        for element in &composite_elements {
            if let TimelineCompositeElement::Media(media) = element
                && media.processor_input_plan.is_some()
            {
                sources.touch_current(media.frame);
            }
        }
    }

    finish_cpu_visual_output(context, target, rendered.frame, &color_context)
}

fn finish_cpu_visual_output(
    context: &mut ExportFrameRenderContext<'_>,
    target: SequenceRenderTarget<'_>,
    frame: CpuColorFrame,
    color_context: &ProgramColorContext,
) -> Result<(), String> {
    let frame_contract = context.delivery_pixels.frame;
    let frame = if context.alpha_mode == ExportAlphaMode::FlattenBlack
        && !matches!(&target, SequenceRenderTarget::Working(_))
    {
        flatten_cpu_delivery_frame(frame, context.cancellation)?
    } else {
        frame
    };
    let output_target = match target {
        SequenceRenderTarget::Working(output) => {
            *output = Some(frame);
            return Ok(());
        }
        SequenceRenderTarget::Resident(resident) => {
            return finish_export_gpu_visual_output_resident(
                context,
                color_context,
                ExportGpuBoundaryInput::Cpu(&frame),
                resident,
            );
        }
        SequenceRenderTarget::Deliverable(canvas) => canvas,
    };

    let mut gpu_output_fallback_reasons = ExportGpuOutputFallbackBreakdown::default();
    let mut gpu_output_attempts = 0u64;
    let mut gpu_output_cpu_fallbacks = 0u64;
    let boundary = export_delivery_output_boundary(color_context, context.delivery_pixels)?;
    if color_context.output_tone_map()
        && boundary.ocio_display_view().is_none()
        && let Some(diagnostics) = context.export_diagnostics.as_deref_mut()
    {
        diagnostics.record_output_transform_issue(
            ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform,
        );
    }
    let output_encoding = if frame_contract.requires_float_output_boundary()
        || context.delivery_pixels.legalizer.is_active()
    {
        mondrian_renderer::ColorFrameEncoding::EncodedFloat
    } else {
        mondrian_renderer::ColorFrameEncoding::EncodedRgba8
    };
    let attempt = if context.visual_session.resource_policy.opportunistic_gpu_acceleration
        && ProgramOutputModule::gpu_accepts_input_alpha(
            frame.descriptor(),
            &boundary,
            output_encoding,
        ) {
        gpu_output_attempts = gpu_output_attempts.saturating_add(1);
        match context.visual_session.gpu_output.execute(
            &frame,
            &boundary,
            context.delivery_pixels,
            context.cancellation,
            output_target,
        ) {
            Ok(attempt) => Some(attempt),
            Err(ExportGpuOutputExecutionError::Canceled) => {
                return Err("export GPU output readback canceled".to_owned());
            }
            Err(ExportGpuOutputExecutionError::DeviceTimedOut) => {
                gpu_output_cpu_fallbacks = gpu_output_cpu_fallbacks.saturating_add(1);
                gpu_output_fallback_reasons = gpu_output_fallback_reasons
                    .add_reason(ExportGpuOutputFallbackReason::ReadbackTimedOut);
                None
            }
            Err(ExportGpuOutputExecutionError::Fallback(reason)) => {
                gpu_output_cpu_fallbacks = gpu_output_cpu_fallbacks.saturating_add(1);
                gpu_output_fallback_reasons = gpu_output_fallback_reasons.add_reason(reason);
                None
            }
            Err(ExportGpuOutputExecutionError::Packing(error)) => {
                return Err(format!(
                    "export GPU output cannot enter the declared FFmpeg pipe: {error}"
                ));
            }
        }
    } else {
        None
    };

    let final_bytes = match attempt {
        Some(attempt) => {
            if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                diagnostics.accumulate(attempt.stage_diagnostics);
            }
            attempt.pipe_bytes
        }
        None => {
            if frame_contract.requires_float_output_boundary()
                || context.delivery_pixels.legalizer.is_active()
            {
                match cpu_output_boundary_float(
                    &frame,
                    &boundary,
                    context.visual_session.composite_scratch.color_execution_mut(),
                ) {
                    Ok(float_result) => {
                        if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                            diagnostics.accumulate(float_result.stage_diagnostics);
                        }
                        let alpha = float_result.frame.descriptor().alpha;
                        let mut encoded = float_result.frame.into_rgba_f32();
                        if context.delivery_pixels.legalizer.is_active() {
                            let compliance = SignalComplianceContract::normalized_rgb(
                                boundary.output_color_space(),
                            )
                            .map_err(|error| {
                                format!("export legalizer contract failed: {error}")
                            })?;
                            legalize_encoded_rgba_f32(
                                &mut encoded.data,
                                compliance,
                                context.delivery_pixels.legalizer,
                            )
                            .map_err(|error| format!("export legalizer failed: {error}"))?;
                        }
                        let flat: &[f32] = bytemuck::cast_slice(&encoded.data);
                        context.delivery_pixels
                            .pack_float(flat, alpha, output_target)
                            .map_err(|error| format!("export CPU float output cannot enter the declared FFmpeg pipe: {error}"))?
                    }
                    Err(float_err) => {
                        if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
                            diagnostics.record_export_output_boundary(
                                gpu_output_attempts,
                                gpu_output_cpu_fallbacks,
                                gpu_output_fallback_reasons,
                            );
                            diagnostics.record_output_precision_failure(
                                ExportOutputPrecisionFailureReason::FloatBoundaryUnavailable,
                            );
                        }
                        return Err(format!(
                            "high-precision export output boundary failed closed; refusing RGBA8 downgrade: {float_err}"
                        ));
                    }
                }
            } else {
                let encoded = ProgramOutputModule::execute_cpu_rgba8(
                    &frame,
                    &boundary,
                    context.visual_session.composite_scratch.color_execution_mut(),
                )
                .map_err(|err| format!("final color transform failed: {err}"))?;
                if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
                    diagnostics.accumulate(encoded.stage_diagnostics);
                }
                frame_contract.pack_rgba8(&encoded.rgba).map_err(|error| {
                    format!("export RGBA8 output cannot enter the declared FFmpeg pipe: {error}")
                })?
            }
        }
    };

    if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
        diagnostics.record_export_output_boundary(
            gpu_output_attempts,
            gpu_output_cpu_fallbacks,
            gpu_output_fallback_reasons,
        );
    }
    *output_target = final_bytes;
    Ok(())
}

fn render_export_clip_effect_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
) -> Result<CpuColorFrame, String> {
    let node = inputs.node();
    let resolution = node.execution_resolution();
    let materialization = node.materialization_contract();
    let author = materialization.author_resolution();
    let color = node.color_context();
    let sampling = materialization.image_sampling(resolution).map_err(|error| error.to_string())?;
    let [element] = node.evaluation().plan().elements.as_slice() else {
        return Err("historical Clip input requires one source layer".into());
    };
    let mut cache = HashMap::new();
    let batches = node.evaluation().temporal_batches();
    if let [batch] = batches
        && let TimelineRenderPlanElement::Media(media) = element
        && batch.placement() == media.placement
    {
        return resolve_export_temporal_batches(context, inputs, batches, &mut cache)?
            .remove(&media.placement)
            .map(|layer| layer.frame)
            .ok_or_else(|| "historical Clip input did not produce its temporal source".into());
    }
    if !batches.is_empty() {
        return Err("historical Clip input has inconsistent temporal ownership".into());
    }
    let mut checkpoint = || {
        context
            .cancellation
            .is_canceled()
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let mut control = EffectProcessorControl::new(&mut checkpoint);
    let (frame, effect, seed, transform) = match element {
        TimelineRenderPlanElement::Media(media) => {
            let decode_limit = context.visual_session.cpu_media_decode_limit(resolution);
            let decoded = decode_export_media_plan(
                context.media,
                media,
                export_cpu_media_limit(node, 0, decode_limit),
                color,
                &mut cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::CpuWorking,
            )?;
            let transform = project_export_picture_affine(
                media.transform,
                decoded.picture_geometry.source_to_display_affine(),
                decoded.source_resolution,
                decoded.extent(),
                author,
                resolution,
                "historical media",
            )?;
            (
                decoded.cpu_frame()?.clone(),
                &media.effect_graph,
                media.frame_seed,
                transform,
            )
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            let rendered = render_export_basic_title_plan(
                context.visual_session,
                materialization,
                title,
                resolution.width,
                resolution.height,
                color.working_color_space(),
            )?;
            (
                rendered.frame,
                &title.effect_graph,
                title.frame_seed,
                rendered.transform,
            )
        }
        TimelineRenderPlanElement::SolidColor(solid) => {
            let frame = context
                .visual_session
                .composite_scratch
                .materialize_effect_input_solid(
                    resolution,
                    sampling,
                    solid.color,
                    color.working_color_space(),
                    &mut control,
                )
                .map_err(|error| error.to_string())?;
            let transform = project_export_affine(
                solid.transform,
                author,
                resolution,
                author,
                resolution,
                "historical solid",
            )?;
            (frame, &solid.effect_graph, solid.frame_seed, transform)
        }
        TimelineRenderPlanElement::NestedSequence(nested) => {
            let frame = prepared_export_nested_output(
                inputs,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?
            .clone();
            let child = export_nested_child(
                inputs.closure(),
                node.id(),
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let source = export_visual_node(inputs.closure(), child)?.author_resolution();
            let transform = project_export_affine(
                nested.transform,
                source,
                decoded_frame_resolution(&frame),
                author,
                resolution,
                "historical nested Sequence",
            )?;
            (frame, &nested.effect_graph, nested.frame_seed, transform)
        }
        _ => return Err("historical Clip input requires an independent picture".into()),
    };
    let raster =
        timeline_effect_input_rasters(context, inputs, &frame, effect, &mut cache, &mut control)?;
    let bindings = raster.iter().map(auxiliary::RegisteredInputs::inputs).collect::<Vec<_>>();
    let sets = raster
        .iter()
        .zip(&bindings)
        .map(|(set, values)| {
            mondrian_renderer::TimelineAuxiliaryInputs::new(&set.graph, set.primary, values)
        })
        .collect::<Vec<_>>();
    context
        .visual_session
        .composite_scratch
        .execute_clip_effect_input(
            &frame,
            effect,
            seed,
            transform,
            TimelineEffectColorRuntime::new(color.engine(), color.working_color_space(), sampling)
                .with_auxiliary_inputs(&sets),
            &mut control,
        )
        .map_err(|error| format!("historical Clip input failed: {error:?}"))
}

fn timeline_effect_input_rasters(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    frame: &CpuColorFrame,
    effect: &Arc<mondrian_effects::CompiledEffectGraph>,
    cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    control: &mut EffectProcessorControl<'_>,
) -> Result<Vec<auxiliary::RegisteredInputs>, String> {
    let sample = inputs.node().clip_effect_input().ok_or("missing historical Clip input")?;
    let element = TimelineCompositeElement::Media(TimelineMediaLayer {
        frame,
        opacity: 1.0,
        blend_mode: mondrian_core::BlendMode::Normal,
        transform: mondrian_effects::IDENTITY_AFFINE,
        effect_graph: Arc::clone(effect),
        frame_seed: sample.frame_seed(),
        processor_input_plan: None,
    });
    let domain = mondrian_renderer::timeline_auxiliary_frame_view(frame);
    auxiliary::prepare_rasters(
        inputs,
        &[element],
        (domain.extent(), domain.sampling()),
        context,
        cache,
        control,
    )
}
