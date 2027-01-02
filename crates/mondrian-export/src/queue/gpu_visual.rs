use super::*;

pub(super) fn render_prepared_visual_node_gpu_into(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    target: SequenceRenderTarget<'_>,
) -> Result<(), ExportPreparedVisualError> {
    let flatten_black = matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    ) && context.alpha_mode == ExportAlphaMode::FlattenBlack;
    let (output, _) = render_prepared_visual_node_gpu(context, inputs, flatten_black)?;
    match target {
        SequenceRenderTarget::Deliverable(canvas) => {
            finish_export_gpu_visual_output(context, inputs.node().color_context(), output, canvas)?
        }
        SequenceRenderTarget::Resident(resident) => finish_export_gpu_visual_output_resident(
            context,
            inputs.node().color_context(),
            ExportGpuBoundaryInput::Gpu(&output),
            resident,
        )?,
        SequenceRenderTarget::Working(_) => {
            return Err("GPU visual root requires an output-boundary target".to_owned().into());
        }
    }
    Ok(())
}

pub(super) fn render_prepared_visual_node_gpu(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    flatten_black: bool,
) -> Result<(GpuColorFrameHandle, Option<mondrian_core::ImageSampling>), ExportPreparedVisualError>
{
    if context.cancellation.is_canceled() {
        return Err("export GPU visual execution canceled".to_owned().into());
    }
    let node = inputs.node();
    if let Some((_, batch)) = resident_historical_temporal_input(node) {
        return render_export_resident_temporal_input(context, inputs, batch)
            .map(|layer| (layer.frame, Some(layer.sampling)));
    }
    let materialization = node.materialization_contract();
    let author_resolution = materialization.author_resolution();
    let resolution = node.execution_resolution();
    let Resolution { width, height } = resolution;
    let color_context = node.color_context().clone();
    let render_plan = node.evaluation().plan();
    if !node.evaluation().payload().heterogeneous.is_empty()
        || !resident_media_temporal_batches(node)
    {
        return Err(
            "heterogeneous or temporal work escaped Export GPU visual preflight"
                .to_owned()
                .into(),
        );
    }

    let mut temporal_layers = HashMap::new();
    for batch in node.evaluation().temporal_batches() {
        let layer = render_export_resident_temporal_input(context, inputs, batch)?;
        temporal_layers.insert(batch.placement(), layer);
    }
    let mut decode_cache = HashMap::<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>::with_capacity(
        render_plan.len().saturating_mul(2),
    );
    let mut decoded_media =
        std::iter::repeat_with(|| None).take(render_plan.len()).collect::<Vec<_>>();
    let mut title_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<ResolvedExportTitle>>>();
    let mut nested_media = std::iter::repeat_with(|| None)
        .take(render_plan.len())
        .collect::<Vec<Option<GpuColorFrameHandle>>>();

    for (index, element) in render_plan.elements.iter().enumerate() {
        match element {
            TimelineRenderPlanElement::Media(media) => {
                if temporal_layers.contains_key(&media.placement) {
                    continue;
                }
                decoded_media[index] = Some(decode_export_media_plan(
                    context.media,
                    media,
                    Some(resolution),
                    &color_context,
                    &mut decode_cache,
                    context.input_color_counts.as_deref_mut(),
                    context.stage_diagnostics.as_deref_mut(),
                    context.visual_session,
                    context.cancellation,
                    export_gpu_source_decode_route(&media.effect_graph),
                )?);
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                title_media[index] = Some(render_export_basic_title_plan(
                    context.visual_session,
                    materialization,
                    title,
                    width,
                    height,
                    color_context.working_color_space(),
                )?);
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                nested_media[index] = Some(prepared_export_nested_gpu_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?);
            }
            TimelineRenderPlanElement::Adjustment(_)
            | TimelineRenderPlanElement::TimelineGrade(_)
            | TimelineRenderPlanElement::SolidColor(_)
            | TimelineRenderPlanElement::CrossDissolve(_)
            | TimelineRenderPlanElement::RegisteredTransition(_) => {}
        }
    }

    let mut gpu_elements =
        Vec::with_capacity(render_plan.len().saturating_add(usize::from(flatten_black)));
    if flatten_black {
        gpu_elements.push(GpuVisualFrameElement::Source(Box::new(
            GpuVisualSourceLayer {
                source: GpuVisualFrameSource::Solid(mondrian_core::Color::BLACK),
                opacity: 1.0,
                blend_mode: mondrian_core::BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &identity_compiled_effect_graph().ok_or_else(|| {
                        "renderer could not prepare the identity Effect graph".to_owned()
                    })?,
                )?,
                spatial_plan: None,
                frame_seed: 0,
            },
        )));
    }

    for (index, element) in render_plan.elements.iter().enumerate() {
        let gpu_element = match element {
            TimelineRenderPlanElement::Media(media) => {
                let (source, source_resolution, source_affine, sampling) =
                    if let Some(layer) = temporal_layers.get(&media.placement) {
                        (
                            GpuVisualFrameSource::GpuWorking(layer.frame.clone()),
                            layer.source_resolution,
                            layer.source_to_display_affine,
                            Some(layer.sampling),
                        )
                    } else {
                        let decoded = decoded_media[index].as_ref().ok_or_else(|| {
                            "GPU media plan was not resolved before compositing".to_owned()
                        })?;
                        (
                            decoded.gpu_source()?,
                            decoded.source_resolution,
                            decoded.picture_geometry.source_to_display_affine(),
                            decoded.image_sampling(),
                        )
                    };
                let (source_width, source_height) = source.extent(width, height);
                let transform = project_export_picture_affine(
                    media.transform,
                    source_affine,
                    source_resolution,
                    Resolution { width: source_width, height: source_height },
                    author_resolution,
                    resolution,
                    "GPU media",
                )?;
                let effect = lower_export_gpu_source_effect(
                    context,
                    inputs,
                    &media.effect_graph,
                    media.placement,
                    &source,
                    sampling,
                    transform,
                    resolution,
                    &mut decode_cache,
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_plan: effect.point,
                    spatial_plan: effect.spatial,
                    frame_seed: media.frame_seed,
                }))
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let resolved = title_media[index].as_ref().ok_or_else(|| {
                    "GPU Basic Title plan was not resolved before compositing".to_owned()
                })?;
                let source = export_gpu_cpu_source(&resolved.frame, false);
                let effect = lower_export_gpu_source_effect(
                    context,
                    inputs,
                    &title.effect_graph,
                    title.placement,
                    &source,
                    Some(resolved.frame.rgba_f32().sampling),
                    resolved.transform,
                    resolution,
                    &mut decode_cache,
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source,
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform: resolved.transform,
                    effect_plan: effect.point,
                    spatial_plan: effect.spatial,
                    frame_seed: title.frame_seed,
                }))
            }
            TimelineRenderPlanElement::NestedSequence(nested) => {
                let frame = nested_media[index].as_ref().ok_or_else(|| {
                    "GPU nested Sequence plan was not resolved before compositing".to_owned()
                })?;
                let child_id = export_nested_child(
                    inputs.closure(),
                    node.id(),
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?;
                let child = export_visual_node(inputs.closure(), child_id)?;
                let source_resolution = child.author_resolution();
                let descriptor = frame.descriptor();
                let sampled = Resolution { width: descriptor.width, height: descriptor.height };
                let transform = project_export_affine(
                    nested.transform,
                    source_resolution,
                    sampled,
                    author_resolution,
                    resolution,
                    "GPU nested Sequence",
                )?;
                let source = GpuVisualFrameSource::GpuWorking(frame.clone());
                let effect = lower_export_gpu_source_effect(
                    context,
                    inputs,
                    &nested.effect_graph,
                    nested.placement,
                    &source,
                    child.materialization_contract().image_sampling(sampled).ok(),
                    transform,
                    resolution,
                    &mut decode_cache,
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source,
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    effect_plan: effect.point,
                    spatial_plan: effect.spatial,
                    frame_seed: nested.frame_seed,
                }))
            }
            TimelineRenderPlanElement::SolidColor(solid) => {
                let transform = project_export_affine(
                    solid.transform,
                    author_resolution,
                    resolution,
                    author_resolution,
                    resolution,
                    "GPU solid color",
                )?;
                let source = GpuVisualFrameSource::Solid(solid.color);
                let effect = lower_export_gpu_source_effect(
                    context,
                    inputs,
                    &solid.effect_graph,
                    solid.placement,
                    &source,
                    materialization.image_sampling(resolution).ok(),
                    transform,
                    resolution,
                    &mut decode_cache,
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source,
                    opacity: solid.opacity,
                    blend_mode: solid.blend_mode,
                    transform,
                    effect_plan: effect.point,
                    spatial_plan: effect.spatial,
                    frame_seed: solid.frame_seed,
                }))
            }
            TimelineRenderPlanElement::Adjustment(adjustment) => {
                GpuVisualFrameElement::Adjustment {
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &adjustment.effect_graph,
                    )?,
                    opacity: adjustment.opacity,
                    blend_policy: adjustment.blend_policy,
                    frame_seed: adjustment.frame_seed,
                }
            }
            TimelineRenderPlanElement::TimelineGrade(grade) => GpuVisualFrameElement::Adjustment {
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &grade.effect_graph,
                )?,
                opacity: 1.0,
                blend_policy: mondrian_effects::EffectPassBlendPolicy::Mix,
                frame_seed: grade.frame_seed,
            },
            TimelineRenderPlanElement::RegisteredTransition(_) => {
                return Err(
                    "registered Transition requires its declared CPU Float32 compositor"
                        .to_owned()
                        .into(),
                );
            }
            TimelineRenderPlanElement::CrossDissolve(transition) => {
                GpuVisualFrameElement::CrossDissolve {
                    left: lower_export_gpu_transition_input(
                        context,
                        inputs,
                        materialization,
                        resolution,
                        &color_context,
                        &transition.left,
                        &mut decode_cache,
                    )?,
                    right: lower_export_gpu_transition_input(
                        context,
                        inputs,
                        materialization,
                        resolution,
                        &color_context,
                        &transition.right,
                        &mut decode_cache,
                    )?,
                    progress: transition.progress as f32,
                }
            }
        };
        gpu_elements.push(gpu_element);
    }

    let effect_input_sampling = if node.clip_effect_input().is_some() {
        match render_plan.elements.as_slice() {
            [TimelineRenderPlanElement::Media(_)] => {
                decoded_media[0].as_ref().and_then(|decoded| decoded.image_sampling())
            }
            [TimelineRenderPlanElement::BasicTitle(_)] => {
                title_media[0].as_ref().map(|title| title.frame.rgba_f32().sampling)
            }
            [TimelineRenderPlanElement::NestedSequence(nested)] => {
                let child_id = export_nested_child(
                    inputs.closure(),
                    node.id(),
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?;
                let child = export_visual_node(inputs.closure(), child_id)?;
                Some(
                    child
                        .materialization_contract()
                        .image_sampling(child.execution_resolution())
                        .map_err(|error| error.to_string())?,
                )
            }
            [TimelineRenderPlanElement::SolidColor(_)] => Some(
                materialization.image_sampling(resolution).map_err(|error| error.to_string())?,
            ),
            _ => return Err("historical Effect input has no single GPU source".to_owned().into()),
        }
        .ok_or_else(|| "historical GPU Effect input has no actual sampling".to_owned())
        .map(Some)?
    } else {
        None
    };
    let request = GpuVisualFrameRequest {
        width,
        height,
        working_color_space: color_context.working_color_space(),
        color_engine: color_context.engine().clone(),
        elements: &gpu_elements,
    };
    let record = if effect_input_sampling.is_some() {
        context.visual_session.gpu_output.record_prepared_gpu_node(
            request,
            context.cancellation,
            true,
        )?
    } else {
        context
            .visual_session
            .gpu_output
            .record_visual_node(request, context.cancellation)?
    };
    for element in &gpu_elements {
        match element {
            GpuVisualFrameElement::Source(source) => {
                context.visual_session.record_native_source_execution(&source.source);
            }
            GpuVisualFrameElement::CrossDissolve { left, right, .. } => {
                for input in [left, right] {
                    if let GpuVisualTransitionInput::Source(source) = input {
                        context.visual_session.record_native_source_execution(&source.source);
                    }
                }
            }
            GpuVisualFrameElement::Adjustment { .. } => {}
        }
    }
    if flatten_black
        && record.output.descriptor().alpha != mondrian_renderer::ColorFrameAlpha::Opaque
    {
        return Err(format!(
            "GPU visual flatten-black output did not prove opaque alpha: {:?}",
            record.output.descriptor().alpha
        )
        .into());
    }
    match context.visual_session.visual_diagnostics.gpu_visual_working_float_decision {
        Some(existing) if existing != record.working_float_decision => {
            return Err("Export GPU visual nodes disagreed on working-float policy"
                .to_owned()
                .into());
        }
        Some(_) => {}
        None => {
            context.visual_session.visual_diagnostics.gpu_visual_working_float_decision =
                Some(record.working_float_decision);
        }
    }
    context.visual_session.visual_diagnostics.gpu_visual_nodes_completed = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_nodes_completed
        .saturating_add(1);
    context.visual_session.visual_diagnostics.gpu_visual_compact_yuv_sources = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_compact_yuv_sources
        .saturating_add(record.compact_yuv_sources);
    if !inputs.is_root() {
        context.visual_session.visual_diagnostics.gpu_visual_nested_outputs = context
            .visual_session
            .visual_diagnostics
            .gpu_visual_nested_outputs
            .saturating_add(1);
    }
    context.visual_session.visual_diagnostics.gpu_visual_data_texture_uploads = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_data_texture_uploads
        .saturating_add(record.compositing_diagnostics.data_texture_uploads);
    let spatial_effect_layers =
        &mut context.visual_session.visual_diagnostics.gpu_visual_spatial_effect_layers;
    *spatial_effect_layers =
        spatial_effect_layers.saturating_add(record.compositing_diagnostics.spatial_effect_layers);
    let active = record.active_working_set.total();
    context.visual_session.visual_diagnostics.gpu_visual_peak_active_bytes = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_peak_active_bytes
        .max(active.bytes);
    context.visual_session.visual_diagnostics.gpu_visual_peak_active_textures = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_peak_active_textures
        .max(active.textures);
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(record.color_stage_diagnostics);
    }
    if let Some(diagnostics) = context.composite_diagnostics.as_deref_mut() {
        diagnostics.accumulate(TimelineCompositeDiagnostics {
            elements: render_plan.len() as u64,
            float_linear_composites: 1,
            effect_gpu_executed: gpu_elements.len() as u64,
            ..TimelineCompositeDiagnostics::default()
        });
    }
    Ok((record.output, effect_input_sampling))
}

pub(super) fn export_gpu_cpu_source(
    frame: &CpuColorFrame,
    is_data_texture: bool,
) -> GpuVisualFrameSource {
    if is_data_texture {
        GpuVisualFrameSource::DataTexture(Arc::new(frame.clone()))
    } else {
        GpuVisualFrameSource::Working(Arc::new(frame.clone()))
    }
}

fn lower_export_gpu_effect_plan(
    visual_session: &mut ExportVisualRenderSession,
    graph: &Arc<mondrian_effects::CompiledEffectGraph>,
) -> Result<Arc<mondrian_effects::CompiledEffectGpuPlan>, String> {
    visual_session
        .composite_scratch
        .get_or_lower_effect_gpu_plan(graph)
        .map_err(|blocker| format!("Effect graph escaped Export GPU preflight: {blocker:?}"))
}

struct ExportGpuSourceEffect {
    point: Arc<mondrian_effects::CompiledEffectGpuPlan>,
    spatial: Option<GpuVisualSpatialPlan>,
}

#[allow(clippy::too_many_arguments)]
fn lower_export_gpu_source_effect(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    graph: &Arc<mondrian_effects::CompiledEffectGraph>,
    placement: TimelineClipExecutionRef,
    source: &GpuVisualFrameSource,
    source_sampling: Option<mondrian_core::ImageSampling>,
    transform: [f32; 6],
    canvas: Resolution,
    cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<ExportGpuSourceEffect, ExportPreparedVisualError> {
    let scratch = &mut context.visual_session.composite_scratch;
    let route = scratch
        .get_or_lower_effect_gpu_route(graph)
        .map_err(|blocker| format!("Effect graph escaped Export GPU preflight: {blocker:?}"))?;
    let pipeline = match route {
        GpuRoute::Point(point) => return Ok(ExportGpuSourceEffect { point, spatial: None }),
        GpuRoute::Spatial(pipeline) => pipeline,
    };
    let mut pipeline = match source_sampling {
        Some(sampling) if pipeline.requires_image_sampling() => {
            Arc::new(pipeline.with_image_sampling(sampling))
        }
        _ => pipeline,
    };
    if pipeline.requires_scene_projection() {
        let canvas_sampling = inputs
            .node()
            .materialization_contract()
            .image_sampling(canvas)
            .map_err(|error| format!("invalid Glass canvas sampling: {error}"))?;
        let projection =
            mondrian_effects::SceneProjection::from_layer(transform, canvas_sampling).ok();
        pipeline = Arc::new(pipeline.with_scene_projection(projection));
    }
    let (width, height) = source.extent(canvas.width, canvas.height);
    let slots = graph.auxiliary_inputs().iter().map(|input| input.slot()).collect::<Vec<_>>();
    let plan = mondrian_renderer::spatial_driver::gpu_spatial_chain_plan_with_auxiliary(
        &pipeline, width, height, &slots,
    );
    let source_on_gpu = matches!(
        source,
        GpuVisualFrameSource::GpuWorking(_)
            | GpuVisualFrameSource::Native { .. }
            | GpuVisualFrameSource::Solid(_)
    );
    let choice = choose_spatial_chain_for_plan(
        plan.as_ref(),
        width,
        height,
        source_on_gpu,
        scratch.spatial_chain_preference(),
    );
    scratch.record_spatial_chain_choice(&choice);
    if !choice.use_gpu {
        return Err(ExportPreparedVisualError::SpatialChainRefused {
            width,
            height,
            reason: choice.reason,
        });
    }
    let identity = identity_compiled_effect_graph()
        .ok_or_else(|| "renderer could not prepare the identity Effect graph".to_owned())?;
    let point = lower_export_gpu_effect_plan(context.visual_session, &identity)?;
    let auxiliary = auxiliary::prepare_gpu_rasters(
        context,
        inputs,
        graph,
        placement,
        (EffectFrameExtent::new(width, height), source_sampling),
        cache,
    )?;
    Ok(ExportGpuSourceEffect {
        point,
        spatial: Some(GpuVisualSpatialPlan { pipeline, auxiliary }),
    })
}

#[allow(clippy::too_many_arguments)]
fn export_gpu_source_decode_route(
    graph: &mondrian_effects::CompiledEffectGraph,
) -> ExportDecodedSourceRoute {
    if data_planes::uses_native(graph) {
        // The primary and the raw map must share the original encoded grid.
        // Upload the full working picture, then run the spatial stage on device.
        return ExportDecodedSourceRoute::CpuWorking;
    }
    if graph
        .auxiliary_inputs()
        .iter()
        .any(|input| graph.input_history_binding(input.slot()).is_some())
    {
        // The historical entering value uses the temporal decoder's working
        // conversion. The current cell must interpret the same stream the same way.
        ExportDecodedSourceRoute::CpuWorking
    } else {
        ExportDecodedSourceRoute::GpuInput
    }
}

fn lower_export_gpu_transition_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    resolution: Resolution,
    color_context: &ProgramColorContext,
    plan: &TimelineTransitionInputPlan,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<GpuVisualTransitionInput, ExportPreparedVisualError> {
    let author_resolution = materialization.author_resolution();
    let Resolution { width, height } = resolution;
    Ok(match plan {
        TimelineTransitionInputPlan::Transparent => GpuVisualTransitionInput::Transparent,
        TimelineTransitionInputPlan::Media(media) => {
            let decoded = decode_export_media_plan(
                context.media,
                media,
                Some(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                export_gpu_source_decode_route(&media.effect_graph),
            )?;
            let transform = project_export_picture_affine(
                media.transform,
                decoded.picture_geometry.source_to_display_affine(),
                decoded.source_resolution,
                decoded.extent(),
                author_resolution,
                resolution,
                "GPU Transition media",
            )?;
            let source = decoded.gpu_source()?;
            let effect = lower_export_gpu_source_effect(
                context,
                inputs,
                &media.effect_graph,
                media.placement,
                &source,
                decoded.image_sampling(),
                transform,
                resolution,
                decode_cache,
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                effect_plan: effect.point,
                spatial_plan: effect.spatial,
                frame_seed: media.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::BasicTitle(title) => {
            let resolved = render_export_basic_title_plan(
                context.visual_session,
                materialization,
                title,
                width,
                height,
                color_context.working_color_space(),
            )?;
            let source = export_gpu_cpu_source(&resolved.frame, false);
            let effect = lower_export_gpu_source_effect(
                context,
                inputs,
                &title.effect_graph,
                title.placement,
                &source,
                Some(resolved.frame.rgba_f32().sampling),
                resolved.transform,
                resolution,
                decode_cache,
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source,
                opacity: title.opacity,
                blend_mode: title.blend_mode,
                transform: resolved.transform,
                effect_plan: effect.point,
                spatial_plan: effect.spatial,
                frame_seed: title.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            let frame = prepared_export_nested_gpu_output(
                inputs,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let child_id = export_nested_child(
                inputs.closure(),
                inputs.node().id(),
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let child = export_visual_node(inputs.closure(), child_id)?;
            let source_resolution = child.author_resolution();
            let descriptor = frame.descriptor();
            let sampled = Resolution { width: descriptor.width, height: descriptor.height };
            let transform = project_export_affine(
                nested.transform,
                source_resolution,
                sampled,
                author_resolution,
                resolution,
                "GPU Transition nested Sequence",
            )?;
            let source = GpuVisualFrameSource::GpuWorking(frame);
            let effect = lower_export_gpu_source_effect(
                context,
                inputs,
                &nested.effect_graph,
                nested.placement,
                &source,
                child.materialization_contract().image_sampling(sampled).ok(),
                transform,
                resolution,
                decode_cache,
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source,
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                effect_plan: effect.point,
                spatial_plan: effect.spatial,
                frame_seed: nested.frame_seed,
            }))
        }
        TimelineTransitionInputPlan::SolidColor(solid) => {
            let transform = project_export_affine(
                solid.transform,
                author_resolution,
                resolution,
                author_resolution,
                resolution,
                "GPU Transition solid color",
            )?;
            let source = GpuVisualFrameSource::Solid(solid.color);
            let effect = lower_export_gpu_source_effect(
                context,
                inputs,
                &solid.effect_graph,
                solid.placement,
                &source,
                materialization.image_sampling(resolution).ok(),
                transform,
                resolution,
                decode_cache,
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source,
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform,
                effect_plan: effect.point,
                spatial_plan: effect.spatial,
                frame_seed: solid.frame_seed,
            }))
        }
    })
}

fn finish_export_gpu_visual_output(
    context: &mut ExportFrameRenderContext<'_>,
    color_context: &ProgramColorContext,
    output: GpuColorFrameHandle,
    canvas: &mut Vec<u8>,
) -> Result<(), String> {
    let boundary = export_delivery_output_boundary(color_context, context.delivery_pixels)?;
    if color_context.output_tone_map()
        && boundary.ocio_display_view().is_none()
        && let Some(diagnostics) = context.export_diagnostics.as_deref_mut()
    {
        diagnostics.record_output_transform_issue(
            ExportOutputTransformIssueReason::ToneMapRequestedWithoutExportViewTransform,
        );
    }
    let attempt = context
        .visual_session
        .gpu_output
        .execute_gpu_frame(
            &output,
            &boundary,
            context.delivery_pixels,
            context.cancellation,
            canvas,
        )
        .map_err(|error| match error {
            ExportGpuOutputExecutionError::Canceled => {
                "export GPU visual output readback canceled".to_owned()
            }
            ExportGpuOutputExecutionError::DeviceTimedOut => {
                "export GPU visual output readback timed out".to_owned()
            }
            ExportGpuOutputExecutionError::Fallback(reason) => {
                format!("export GPU visual output failed closed: {reason:?}")
            }
            ExportGpuOutputExecutionError::Packing(error) => {
                format!("export GPU visual output cannot enter the declared FFmpeg pipe: {error}")
            }
        })?;
    context.visual_session.visual_diagnostics.gpu_visual_output_readbacks = context
        .visual_session
        .visual_diagnostics
        .gpu_visual_output_readbacks
        .saturating_add(1);
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(attempt.stage_diagnostics);
    }
    if let Some(diagnostics) = context.export_diagnostics.as_deref_mut() {
        diagnostics.record_export_output_boundary(
            1,
            0,
            ExportGpuOutputFallbackBreakdown::default(),
        );
    }
    *canvas = attempt.pipe_bytes;
    Ok(())
}

pub(super) fn finish_export_gpu_visual_output_resident(
    context: &mut ExportFrameRenderContext<'_>,
    color_context: &ProgramColorContext,
    input: ExportGpuBoundaryInput<'_>,
    resident: &mut Option<GpuResidentEncoderInputLease>,
) -> Result<(), String> {
    if context.delivery_pixels.legalizer.is_active() {
        return Err(
            "resident encode requires GPU legalizer lowering; CPU legalizer is active".to_owned(),
        );
    }
    let boundary = export_delivery_output_boundary(color_context, context.delivery_pixels)?;
    let attempt = context
        .visual_session
        .gpu_output
        .execute_resident(
            input,
            &boundary,
            context.delivery_pixels.frame.gpu_boundary_texture_format(),
            context.cancellation,
        )
        .map_err(|error| format!("resident export output boundary failed: {error:?}"))?;
    if let Some(diagnostics) = context.stage_diagnostics.as_deref_mut() {
        diagnostics.accumulate(attempt.stage_diagnostics);
    }
    *resident = Some(attempt.source);
    Ok(())
}

struct PreparedExportResidentTemporalLayer {
    frame: GpuColorFrameHandle,
    sampling: mondrian_core::ImageSampling,
    source_resolution: Resolution,
    source_to_display_affine: [f32; 6],
}

fn render_export_resident_temporal_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batch: &TimelineTemporalDemandBatch,
) -> Result<PreparedExportResidentTemporalLayer, ExportPreparedVisualError> {
    use mondrian_effects::{EffectTemporalFrameProvider, PreparedTemporalAuxiliarySet};

    let schedule = batch
        .execution()
        .plan_gpu_execution()
        .map_err(|error| ExportPreparedVisualError::TemporalPictureRefused(error.to_string()))?;
    let cancellation = context.cancellation;
    let mut cache = HashMap::new();
    let mut sources = prepare_export_temporal_sources(context, inputs, batch, &mut cache)?;
    let mut checkpoint = || {
        cancellation
            .is_canceled()
            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
    };
    let mut control = EffectProcessorControl::new(&mut checkpoint);
    let mut resident_auxiliary = Vec::new();
    let mut auxiliary = match auxiliary::prepare_temporal_rasters(
        inputs,
        batch,
        context,
        &mut cache,
        &mut control,
        |picture| {
            if batch.source_demands().is_empty() {
                sources.source_resolution = Some(picture.source_resolution);
                sources.source_to_display_affine =
                    Some(picture.picture_geometry.source_to_display_affine());
            }
        },
        Some(&mut resident_auxiliary),
    )? {
        Some(auxiliary) => auxiliary,
        None => PreparedTemporalAuxiliarySet::prepare(
            sources.frames.source_identity().map_err(|error| error.to_string())?,
            schedule.request().generation(),
            std::iter::empty(),
        )
        .map_err(|error| error.to_string())?,
    };
    let (frame, dispatches) = context
        .visual_session
        .gpu_output
        .record_temporal_picture(
            &schedule,
            &mut sources.frames,
            &mut auxiliary,
            inputs.node().color_context().working_color_space(),
            cancellation,
            &resident_auxiliary,
        )
        .map_err(ExportPreparedVisualError::TemporalPictureRefused)?;
    let diagnostics = &mut context.visual_session.visual_diagnostics;
    diagnostics.temporal_gpu_schedules = diagnostics.temporal_gpu_schedules.saturating_add(1);
    diagnostics.temporal_gpu_dispatches =
        diagnostics.temporal_gpu_dispatches.saturating_add(dispatches as u64);
    Ok(PreparedExportResidentTemporalLayer {
        frame,
        sampling: batch.execution_request().sampling(),
        source_resolution: sources
            .source_resolution
            .unwrap_or(inputs.node().execution_resolution()),
        source_to_display_affine: sources
            .source_to_display_affine
            .unwrap_or(mondrian_effects::IDENTITY_AFFINE),
    })
}
