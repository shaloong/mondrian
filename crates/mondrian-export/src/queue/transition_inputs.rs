use super::*;

pub(super) fn resolve_export_transition_input(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    input: &TimelineTransitionInputPlan,
    resolution: Resolution,
    color_context: &ProgramColorContext,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    temporal_layers: &HashMap<TimelineClipExecutionRef, PreparedExportTemporalLayer>,
) -> Result<ResolvedExportTransitionInput, String> {
    let Resolution { width, height } = resolution;
    if let Some(placement) = transition_input_placement(input)
        && let Some(temporal) = temporal_layers.get(&placement)
    {
        return Ok(ResolvedExportTransitionInput::Temporal(temporal.clone()));
    }
    Ok(match input {
        TimelineTransitionInputPlan::Transparent => ResolvedExportTransitionInput::Transparent,
        TimelineTransitionInputPlan::SolidColor(_) => ResolvedExportTransitionInput::SolidColor,
        TimelineTransitionInputPlan::BasicTitle(title) => {
            ResolvedExportTransitionInput::BasicTitle(render_export_basic_title_plan(
                context.visual_session,
                materialization,
                title,
                width,
                height,
                color_context.working_color_space(),
            )?)
        }
        TimelineTransitionInputPlan::Media(media) => {
            ResolvedExportTransitionInput::Decoded(decode_export_media_plan(
                context.media,
                media,
                context.visual_session.cpu_media_decode_limit(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::CpuWorking,
            )?)
        }
        TimelineTransitionInputPlan::NestedSequence(nested) => {
            ResolvedExportTransitionInput::Nested(
                prepared_export_nested_output(
                    inputs,
                    nested.placement,
                    PreparedVisualNestedSample::Current,
                )?
                .clone(),
            )
        }
    })
}

fn transition_input_placement(
    input: &TimelineTransitionInputPlan,
) -> Option<TimelineClipExecutionRef> {
    match input {
        TimelineTransitionInputPlan::Transparent => None,
        TimelineTransitionInputPlan::Media(media) => Some(media.placement),
        TimelineTransitionInputPlan::SolidColor(solid) => Some(solid.placement),
        TimelineTransitionInputPlan::BasicTitle(title) => Some(title.placement),
        TimelineTransitionInputPlan::NestedSequence(nested) => Some(nested.placement),
    }
}

pub(super) fn decoded_frame_resolution(frame: &CpuColorFrame) -> Resolution {
    let descriptor = frame.descriptor();
    Resolution { width: descriptor.width, height: descriptor.height }
}

pub(super) fn project_export_affine(
    transform: [f32; 6],
    source_authoring: Resolution,
    source_sampled: Resolution,
    output_authoring: Resolution,
    output_sampled: Resolution,
    source_kind: &str,
) -> Result<[f32; 6], String> {
    project_affine_to_sampled_extents(
        transform,
        source_authoring,
        source_sampled,
        output_authoring,
        output_sampled,
    )
    .ok_or_else(|| format!("{source_kind} export transform geometry is invalid"))
}

pub(super) fn project_export_picture_affine(
    transform: [f32; 6],
    source_to_display_affine: [f32; 6],
    source_authoring: Resolution,
    source_sampled: Resolution,
    output_authoring: Resolution,
    output_sampled: Resolution,
    source_kind: &str,
) -> Result<[f32; 6], String> {
    let interpreted = mondrian_core::compose_picture_affine(transform, source_to_display_affine)
        .ok_or_else(|| format!("{source_kind} picture interpretation geometry is invalid"))?;
    project_export_affine(
        interpreted,
        source_authoring,
        source_sampled,
        output_authoring,
        output_sampled,
        source_kind,
    )
}

pub(super) fn lower_export_transition_input<'a>(
    closure: &PreparedExportVisualClosure,
    parent_node_id: PreparedVisualFrameNodeId,
    materialization: PreparedVisualMaterializationContract,
    resolution: Resolution,
    plan: &'a TimelineTransitionInputPlan,
    resolved: &'a ResolvedExportTransitionInput,
) -> Result<TimelineTransitionInput<'a>, String> {
    let author_resolution = materialization.author_resolution();
    Ok(match (plan, resolved) {
        (TimelineTransitionInputPlan::Transparent, ResolvedExportTransitionInput::Transparent) => {
            TimelineTransitionInput::Transparent
        }
        (
            TimelineTransitionInputPlan::Media(media),
            ResolvedExportTransitionInput::Decoded(frame),
        ) => {
            let transform = project_export_picture_affine(
                media.transform,
                frame.picture_geometry.source_to_display_affine(),
                frame.source_resolution,
                frame.extent(),
                author_resolution,
                resolution,
                "Transition media",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame: frame.cpu_frame()?,
                opacity: media.opacity,
                blend_mode: media.blend_mode,
                transform,
                effect_graph: media.effect_graph.clone(),
                frame_seed: media.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    media.placement,
                    &media.effect_graph,
                )?,
            })
        }
        (
            TimelineTransitionInputPlan::NestedSequence(nested),
            ResolvedExportTransitionInput::Nested(frame),
        ) => {
            let child_id = export_nested_child(
                closure,
                parent_node_id,
                nested.placement,
                PreparedVisualNestedSample::Current,
            )?;
            let source_resolution = export_visual_node(closure, child_id)?.author_resolution();
            let transform = project_export_affine(
                nested.transform,
                source_resolution,
                decoded_frame_resolution(frame),
                author_resolution,
                resolution,
                "Transition nested Sequence",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame,
                opacity: nested.opacity,
                blend_mode: nested.blend_mode,
                transform,
                effect_graph: nested.effect_graph.clone(),
                frame_seed: nested.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    nested.placement,
                    &nested.effect_graph,
                )?,
            })
        }
        (
            TimelineTransitionInputPlan::BasicTitle(title),
            ResolvedExportTransitionInput::BasicTitle(resolved),
        ) => TimelineTransitionInput::Media(TimelineMediaLayer {
            frame: &resolved.frame,
            opacity: title.opacity,
            blend_mode: title.blend_mode,
            transform: resolved.transform,
            effect_graph: title.effect_graph.clone(),
            frame_seed: title.frame_seed,

            processor_input_plan: processor_sources::title_input_plan(
                export_visual_node(closure, parent_node_id)?.program(),
                export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                title.placement,
                &title.effect_graph,
                resolved.source_geometry,
            )?,
        }),
        (
            TimelineTransitionInputPlan::SolidColor(solid),
            ResolvedExportTransitionInput::SolidColor,
        ) => {
            let transform = project_export_affine(
                solid.transform,
                author_resolution,
                resolution,
                author_resolution,
                resolution,
                "Transition solid color",
            )?;
            TimelineTransitionInput::SolidColor(TimelineSolidColorLayer {
                color: solid.color,
                opacity: solid.opacity,
                blend_mode: solid.blend_mode,
                transform,
                effect_graph: solid.effect_graph.clone(),
                frame_seed: solid.frame_seed,

                processor_input_plan: processor_sources::clip_input_plan(
                    export_visual_node(closure, parent_node_id)?.program(),
                    export_visual_node(closure, parent_node_id)?.evaluation().execution_request(),
                    solid.placement,
                    &solid.effect_graph,
                )?,
            })
        }
        (plan, ResolvedExportTransitionInput::Temporal(temporal)) => {
            let (opacity, blend_mode, transform) = match plan {
                TimelineTransitionInputPlan::Media(media) => {
                    (media.opacity, media.blend_mode, media.transform)
                }
                TimelineTransitionInputPlan::NestedSequence(nested) => {
                    (nested.opacity, nested.blend_mode, nested.transform)
                }
                TimelineTransitionInputPlan::SolidColor(solid) => {
                    (solid.opacity, solid.blend_mode, solid.transform)
                }
                TimelineTransitionInputPlan::BasicTitle(title) => {
                    (title.opacity, title.blend_mode, title.transform)
                }
                TimelineTransitionInputPlan::Transparent => {
                    return Err("transparent Transition input cannot own temporal pixels".to_owned())
                }
            };
            let transform = project_export_picture_affine(
                transform,
                temporal.source_to_display_affine,
                temporal.source_resolution,
                decoded_frame_resolution(&temporal.frame),
                author_resolution,
                resolution,
                "Transition temporal source",
            )?;
            TimelineTransitionInput::Media(TimelineMediaLayer {
                frame: &temporal.frame,
                opacity,
                blend_mode,
                transform,
                effect_graph: identity_compiled_effect_graph().ok_or_else(|| {
                    "renderer could not prepare the identity Effect graph".to_owned()
                })?,
                frame_seed: 0,

                processor_input_plan: None,
            })
        }
        _ => {
            return Err("Transition plan and resolved input diverged before compositing".to_owned())
        }
    })
}
