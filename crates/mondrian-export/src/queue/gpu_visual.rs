use super::*;

pub(super) fn render_prepared_visual_node_gpu_into(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    target: SequenceRenderTarget<'_>,
) -> Result<(), String> {
    let flatten_black = matches!(
        &target,
        SequenceRenderTarget::Deliverable(_) | SequenceRenderTarget::Resident(_)
    ) && context.alpha_mode == ExportAlphaMode::FlattenBlack;
    let output = render_prepared_visual_node_gpu(context, inputs, flatten_black)?;
    match target {
        SequenceRenderTarget::Deliverable(canvas) => {
            finish_export_gpu_visual_output(context, inputs.node().color_context(), output, canvas)
        }
        SequenceRenderTarget::Resident(resident) => finish_export_gpu_visual_output_resident(
            context,
            inputs.node().color_context(),
            ExportGpuBoundaryInput::Gpu(&output),
            resident,
        ),
        SequenceRenderTarget::Working(_) => {
            Err("GPU visual root requires an output-boundary target".to_owned())
        }
    }
}

pub(super) fn render_prepared_visual_node_gpu(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    flatten_black: bool,
) -> Result<GpuColorFrameHandle, String> {
    if context.cancellation.is_canceled() {
        return Err("export GPU visual execution canceled".to_owned());
    }
    let node = inputs.node();
    let materialization = node.materialization_contract();
    let author_resolution = materialization.author_resolution();
    let resolution = node.execution_resolution();
    let Resolution { width, height } = resolution;
    let color_context = node.color_context().clone();
    let render_plan = node.evaluation().plan();
    if !node.evaluation().payload().is_empty() || !node.evaluation().temporal_batches().is_empty() {
        return Err(
            "heterogeneous or temporal work escaped Export GPU visual preflight".to_owned(),
        );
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
                    ExportDecodedSourceRoute::GpuInput,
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
                frame_seed: 0,
            },
        )));
    }

    for (index, element) in render_plan.elements.iter().enumerate() {
        let gpu_element = match element {
            TimelineRenderPlanElement::Media(media) => {
                let decoded = decoded_media[index].as_ref().ok_or_else(|| {
                    "GPU media plan was not resolved before compositing".to_owned()
                })?;
                let transform = project_export_picture_affine(
                    media.transform,
                    decoded.picture_geometry.source_to_display_affine(),
                    decoded.source_resolution,
                    decoded.extent(),
                    author_resolution,
                    resolution,
                    "GPU media",
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: decoded.gpu_source()?,
                    opacity: media.opacity,
                    blend_mode: media.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &media.effect_graph,
                    )?,
                    frame_seed: media.frame_seed,
                }))
            }
            TimelineRenderPlanElement::BasicTitle(title) => {
                let resolved = title_media[index].as_ref().ok_or_else(|| {
                    "GPU Basic Title plan was not resolved before compositing".to_owned()
                })?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: export_gpu_cpu_source(&resolved.frame, false),
                    opacity: title.opacity,
                    blend_mode: title.blend_mode,
                    transform: resolved.transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &title.effect_graph,
                    )?,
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
                let source_resolution =
                    export_visual_node(inputs.closure(), child_id)?.author_resolution();
                let descriptor = frame.descriptor();
                let transform = project_export_affine(
                    nested.transform,
                    source_resolution,
                    Resolution { width: descriptor.width, height: descriptor.height },
                    author_resolution,
                    resolution,
                    "GPU nested Sequence",
                )?;
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: GpuVisualFrameSource::GpuWorking(frame.clone()),
                    opacity: nested.opacity,
                    blend_mode: nested.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &nested.effect_graph,
                    )?,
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
                GpuVisualFrameElement::Source(Box::new(GpuVisualSourceLayer {
                    source: GpuVisualFrameSource::Solid(solid.color),
                    opacity: solid.opacity,
                    blend_mode: solid.blend_mode,
                    transform,
                    effect_plan: lower_export_gpu_effect_plan(
                        context.visual_session,
                        &solid.effect_graph,
                    )?,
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
                    "registered Transition requires its declared CPU Float32 compositor".into(),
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

    let record = context.visual_session.gpu_output.record_visual_node(
        GpuVisualFrameRequest {
            width,
            height,
            working_color_space: color_context.working_color_space(),
            color_engine: color_context.engine().clone(),
            elements: &gpu_elements,
        },
        context.cancellation,
    )?;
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
        ));
    }
    match context.visual_session.visual_diagnostics.gpu_visual_working_float_decision {
        Some(existing) if existing != record.working_float_decision => {
            return Err("Export GPU visual nodes disagreed on working-float policy".to_owned());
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
    Ok(record.output)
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

#[allow(clippy::too_many_arguments)]
fn lower_export_gpu_transition_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    resolution: Resolution,
    color_context: &ProgramColorContext,
    plan: &TimelineTransitionInputPlan,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<GpuVisualTransitionInput, String> {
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
                ExportDecodedSourceRoute::GpuInput,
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
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: decoded.gpu_source()?,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &media.effect_graph,
                )?,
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
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: export_gpu_cpu_source(&resolved.frame, false),
                opacity: title.opacity,
                blend_mode: title.blend_mode,
                transform: resolved.transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &title.effect_graph,
                )?,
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
            let source_resolution =
                export_visual_node(inputs.closure(), child_id)?.author_resolution();
            let descriptor = frame.descriptor();
            let transform = project_export_affine(
                nested.transform,
                source_resolution,
                Resolution { width: descriptor.width, height: descriptor.height },
                author_resolution,
                resolution,
                "GPU Transition nested Sequence",
            )?;
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: GpuVisualFrameSource::GpuWorking(frame),
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &nested.effect_graph,
                )?,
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
            GpuVisualTransitionInput::Source(Box::new(GpuVisualSourceLayer {
                source: GpuVisualFrameSource::Solid(solid.color),
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform,
                effect_plan: lower_export_gpu_effect_plan(
                    context.visual_session,
                    &solid.effect_graph,
                )?,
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
