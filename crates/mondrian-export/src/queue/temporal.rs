use super::*;

pub(super) fn resolve_export_temporal_batches(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batches: &[TimelineTemporalDemandBatch],
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<HashMap<TimelineClipExecutionRef, PreparedExportTemporalLayer>, String> {
    use mondrian_effects::EffectProcessorControl;

    let node = inputs.node();
    let color_context = node.color_context().clone();
    let resolution = node.execution_resolution();
    let working_color_space = color_context.working_color_space();
    let mut layers = HashMap::with_capacity(batches.len());
    for batch in batches {
        if context.cancellation.is_canceled() {
            return Err("export temporal dependency preparation was canceled".to_owned());
        }
        let PreparedExportTemporalSources {
            frames: mut prepared,
            mut source_resolution,
            mut source_to_display_affine,
        } = prepare_export_temporal_sources(context, inputs, batch, decode_cache)?;
        let owner = node.evaluation().execution_request();
        let plan = processor_sources::clip_input_plan(
            node.program(),
            owner,
            batch.placement(),
            batch.graph(),
        )?
        .map(|plan| {
            if let Some(domain) = batch.title_image_domain() {
                plan.as_ref()
                    .clone()
                    .with_title_image_domain(domain)
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            } else {
                Ok(plan)
            }
        })
        .transpose()?;
        let mut checkpoint = || {
            context
                .cancellation
                .is_canceled()
                .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
        };
        let mut control = EffectProcessorControl::new(&mut checkpoint);
        let mut auxiliary = auxiliary::prepare_temporal_rasters(
            inputs,
            batch,
            context,
            decode_cache,
            &mut control,
            |picture| {
                if batch.source_demands().is_empty() {
                    source_resolution = Some(picture.source_resolution);
                    source_to_display_affine =
                        Some(picture.picture_geometry.source_to_display_affine());
                }
            },
            None,
        )?;
        control.bind_observation(context.visual_session.composite_scratch.processor_observation());
        let device_requested =
            context.visual_session.resource_policy.opportunistic_gpu_acceleration;
        let device_output = if plan.is_some() {
            // A batch that resolves its upstream input lazily during execution
            // has no frozen source set to upload; keep the scalar route.
            if device_requested {
                record_temporal_cpu_fallback(context);
            }
            None
        } else {
            try_export_temporal_device_schedule(
                context,
                batch,
                &mut prepared,
                auxiliary.as_mut(),
                working_color_space,
            )
        };
        let output = if let Some(output) = device_output {
            output
        } else {
            let session = &mut context.visual_session;
            let cpu = session.composite_scratch.cpu_visual_execution_lease();
            let scratch = &mut session.composite_scratch;
            let mut run = |control: &mut EffectProcessorControl<'_>| {
                if let Some(auxiliary) = auxiliary.as_mut() {
                    scratch.execute_temporal_batch_with_auxiliary(
                        batch,
                        &mut prepared,
                        auxiliary,
                        control,
                    )
                } else {
                    scratch.execute_prepared_temporal_batch_with_control(
                        batch,
                        &mut prepared,
                        control,
                    )
                }
            };
            if let Some(plan) = plan {
                let mut sources = ExportProcessorSources::new(
                    owner,
                    &cpu,
                    context.media,
                    &color_context,
                    decode_cache,
                    context.input_color_counts.as_deref_mut(),
                    context.stage_diagnostics.as_deref_mut(),
                );
                sources.retain_temporal_working_sources(&mut session.temporal_working_sources);
                let authority = sources.authority.clone();
                let mut sources = processor_sources::ExportTimelineProcessorSources {
                    sources: &mut sources,
                    visual: &session.prepared_visual,
                    decode: &mut session.decode_context,
                    titles: &mut session.title_rasterizer,
                    node,
                    cpu,
                };
                let mut inputs = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
                    authority,
                    &mut sources,
                );
                inputs
                    .with_clip_inputs(
                        &plan,
                        None,
                        working_color_space,
                        &mut control,
                        run,
                    )
                    .map_err(|error| format!("export temporal input service failed: {error}"))?
            } else {
                run(&mut control)
            }
            .map_err(|error| format!("export temporal Effect execution failed: {error}"))?
        };
        let tile = output.tile();
        if tile.roi() != tile.frame_extent().full_frame_roi() {
            return Err(
                "export temporal execution did not produce the required full-frame result"
                    .to_owned(),
            );
        }
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            sampling: tile.sampling(),
            width: tile.frame_extent().width(),
            height: tile.frame_extent().height(),
            data: tile.pixels().to_vec(),
            color_space: color_context.working_color_space(),
        });
        let layer = PreparedExportTemporalLayer {
            frame,
            source_resolution: source_resolution.unwrap_or(resolution),
            source_to_display_affine: source_to_display_affine
                .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        };
        if layers.insert(batch.placement(), layer).is_some() {
            return Err(format!(
                "Clip {} produced more than one temporal execution batch",
                batch.placement().clip_id
            ));
        }
    }
    Ok(layers)
}

pub(super) struct PreparedExportTemporalSources {
    pub(super) frames: PreparedTemporalFrameSet,
    pub(super) source_resolution: Option<Resolution>,
    pub(super) source_to_display_affine: Option<[f32; 6]>,
}

pub(super) fn prepare_export_temporal_sources(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batch: &TimelineTemporalDemandBatch,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<PreparedExportTemporalSources, String> {
    let node = inputs.node();
    let materialization = node.materialization_contract();
    let color_context = node.color_context();
    let resolution = node.execution_resolution();
    let mut source_resolution = None;
    let mut source_to_display_affine = None;
    let mut resolved = Vec::with_capacity(batch.source_demands().len());
    for demand in batch.source_demands() {
        let (frame, current_source_resolution, current_source_to_display_affine) =
            resolve_export_temporal_source(
                context,
                inputs,
                materialization,
                color_context,
                resolution,
                batch,
                demand,
                decode_cache,
            )?;
        if source_resolution
            .replace(current_source_resolution)
            .is_some_and(|previous| previous != current_source_resolution)
        {
            return Err(format!(
                "Clip {} temporal requests resolved with inconsistent authoring extents",
                batch.placement().clip_id
            ));
        }
        if source_to_display_affine
            .replace(current_source_to_display_affine)
            .is_some_and(|previous| previous != current_source_to_display_affine)
        {
            return Err(format!(
                "Clip {} temporal requests resolved with inconsistent picture geometry",
                batch.placement().clip_id
            ));
        }
        resolved.push((
            demand.effect_request,
            export_temporal_tile(&frame, demand.effect_request, context.cancellation)?,
        ));
    }
    let source_identity = export_temporal_source_identity(context, inputs, batch, color_context)?;
    let frames = PreparedTemporalFrameSet::prepare(
        source_identity,
        batch.effect_demands().clone(),
        resolved,
    )
    .map_err(|error| format!("export temporal frame set is invalid: {error}"))?;
    Ok(PreparedExportTemporalSources {
        frames,
        source_resolution,
        source_to_display_affine,
    })
}

/// Device attempt for one frozen temporal demand batch.
///
/// The host keeps the scalar executor whenever this refuses. Nothing is
/// published from a partially recorded schedule, so a device refusal and a
/// missing auxiliary raster both degrade to the exact CPU route.
fn try_export_temporal_device_schedule(
    context: &mut ExportFrameRenderContext<'_>,
    batch: &TimelineTemporalDemandBatch,
    frames: &mut PreparedTemporalFrameSet,
    auxiliary: Option<&mut mondrian_effects::PreparedTemporalAuxiliarySet>,
    working_color_space: mondrian_core::WorkingColorSpace,
) -> Option<mondrian_effects::EffectTemporalExecutionOutput> {
    use mondrian_effects::{EffectTemporalFrameProvider, PreparedTemporalAuxiliarySet};

    if !context.visual_session.resource_policy.opportunistic_gpu_acceleration {
        return None;
    }
    let schedule = match batch.execution().plan_gpu_execution() {
        Ok(schedule) => schedule,
        Err(blocker) => {
            tracing::debug!(reason = %blocker, "Export temporal batch keeps the scalar executor");
            record_temporal_cpu_fallback(context);
            return None;
        }
    };
    let mut empty_auxiliary;
    let auxiliary = match auxiliary {
        Some(auxiliary) => auxiliary,
        None => {
            let identity = match frames.source_identity() {
                Ok(identity) => identity,
                Err(error) => {
                    tracing::debug!(reason = %error, "Export temporal batch has no source identity");
                    record_temporal_cpu_fallback(context);
                    return None;
                }
            };
            match PreparedTemporalAuxiliarySet::prepare(
                identity,
                schedule.request().generation(),
                std::iter::empty(),
            ) {
                Ok(empty) => {
                    empty_auxiliary = empty;
                    &mut empty_auxiliary
                }
                Err(error) => {
                    tracing::debug!(reason = %error, "Export temporal batch has no auxiliary set");
                    record_temporal_cpu_fallback(context);
                    return None;
                }
            }
        }
    };
    match context.visual_session.gpu_output.execute_temporal_schedule(
        &schedule,
        frames,
        auxiliary,
        working_color_space,
        context.cancellation,
    ) {
        Ok(executed) => {
            let dispatches = executed.dispatches() as u64;
            let readbacks = executed.readbacks() as u64;
            let diagnostics = &mut context.visual_session.visual_diagnostics;
            diagnostics.temporal_gpu_schedules =
                diagnostics.temporal_gpu_schedules.saturating_add(1);
            diagnostics.temporal_gpu_dispatches =
                diagnostics.temporal_gpu_dispatches.saturating_add(dispatches);
            diagnostics.temporal_gpu_readbacks =
                diagnostics.temporal_gpu_readbacks.saturating_add(readbacks);
            Some(executed.into_output())
        }
        Err(reason) => {
            tracing::debug!(?reason, "Export temporal batch keeps the scalar executor");
            record_temporal_cpu_fallback(context);
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_export_temporal_source(
    context: &mut ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    materialization: PreparedVisualMaterializationContract,
    color_context: &ProgramColorContext,
    resolution: Resolution,
    batch: &TimelineTemporalDemandBatch,
    demand: &mondrian_renderer::TimelineTemporalSourceDemand,
    decode_cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
) -> Result<(CpuColorFrame, Resolution, [f32; 6]), String> {
    if context.cancellation.is_canceled() {
        return Err("export temporal source resolution was canceled".to_owned());
    }
    let (frame, source_resolution, source_to_display_affine) = match &demand.source {
        TimelineTemporalSource::BasicTitle { title } => {
            let domain =
                batch.title_image_domain().ok_or("temporal title lost its bound image domain")?;
            let session = &mut *context.visual_session;
            let scratch = &session.composite_scratch;
            let mut checkpoint = || {
                context
                    .cancellation
                    .is_canceled()
                    .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
            };
            let mut control = mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
            let coverage = batch.effect_demands().coverage_bytes();
            let frame = processor_sources::materialize_title_sample(
                &mut session.title_rasterizer,
                materialization,
                domain,
                title,
                color_context.working_color_space(),
                &mut |bytes| {
                    let bytes = bytes.checked_add(coverage).ok_or(
                        mondrian_effects::EffectTemporalExecutionError::SourceCoverageSizeOverflow,
                    )?;
                    scratch
                        .admit_cpu_active_working_set(
                            bytes as u64,
                            TimelineCpuCompositePrecision::Float32,
                        )
                        .map_err(|error| {
                            mondrian_effects::EffectExecutionError::InputUnavailable {
                                reason: error.to_string(),
                            }
                            .into()
                        })
                },
                &mut control,
            )
            .map_err(|error| error.to_string())?;
            let extent = domain.image().extent();
            (
                frame,
                Resolution { width: extent.width(), height: extent.height() },
                domain.image().sampled_source_to_author(),
            )
        }
        TimelineTemporalSource::Media {
            asset_id,
            source_sample,
            color_space_override,
            picture_overrides,
            alpha_interpretation,
            auto_tone_map,
        } => {
            let plan = TimelineMediaPlan {
                placement: demand.placement,
                asset_id: *asset_id,
                color_space_override: *color_space_override,
                pixel_aspect_ratio_override: picture_overrides.pixel_aspect_ratio,
                field_order_override: picture_overrides.field_order,
                alpha_interpretation: *alpha_interpretation,
                frame_rate_override: None,
                source_sample: *source_sample,
                opacity: 1.0,
                blend_mode: mondrian_core::BlendMode::Normal,
                transform: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                effect_graph: Arc::clone(batch.graph()),
                frame_seed: demand.effect_request.time().numerator(),
                auto_tone_map: *auto_tone_map,
            };
            let decoded = decode_export_media_plan(
                context.media,
                &plan,
                Some(resolution),
                color_context,
                decode_cache,
                context.input_color_counts.as_deref_mut(),
                context.stage_diagnostics.as_deref_mut(),
                context.visual_session,
                context.cancellation,
                ExportDecodedSourceRoute::CpuWorking,
            )?;
            (
                decoded.cpu_frame()?.clone(),
                decoded.source_resolution,
                decoded.picture_geometry.source_to_display_affine(),
            )
        }
        TimelineTemporalSource::NestedSequence { sequence_id, .. } => {
            let child_id = export_nested_child(
                inputs.closure(),
                inputs.node().id(),
                demand.placement,
                PreparedVisualNestedSample::Temporal(demand.effect_request),
            )?;
            let child_node = export_visual_node(inputs.closure(), child_id)?;
            if child_node.sequence_id() != *sequence_id {
                return Err(format!(
                    "prepared temporal binding for Clip {} resolved Sequence {}, expected {sequence_id}",
                    demand.placement.clip_id,
                    child_node.sequence_id()
                ));
            }
            let child_resolution = child_node.execution_resolution();
            let child_author_resolution = child_node.author_resolution();
            let extent = demand.effect_request.frame_extent();
            let expected = Resolution { width: extent.width(), height: extent.height() };
            if child_resolution != expected {
                return Err(format!(
                    "nested Sequence {sequence_id} temporal source extent {:?} differs from admitted Effect extent {:?}; resampling before Effects is not permitted",
                    child_resolution, expected
                ));
            }
            (
                prepared_export_nested_output(
                    inputs,
                    demand.placement,
                    PreparedVisualNestedSample::Temporal(demand.effect_request),
                )?
                .clone(),
                child_author_resolution,
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            )
        }
        TimelineTemporalSource::SolidColor { color } => {
            let extent = demand.effect_request.frame_extent();
            let pixel = [color.r, color.g, color.b, color.a];
            (
                CpuColorFrame::working(WorkingRgbaF32Frame {
                    alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                    sampling: materialization
                        .image_sampling(Resolution {
                            width: extent.width(),
                            height: extent.height(),
                        })
                        .map_err(|error| error.to_string())?,
                    width: extent.width(),
                    height: extent.height(),
                    data: vec![pixel; extent.width() as usize * extent.height() as usize],
                    color_space: color_context.working_color_space(),
                }),
                materialization.author_resolution(),
                [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            )
        }
    };
    let descriptor = frame.descriptor();
    let expected = demand.effect_request.frame_extent();
    if descriptor.width != expected.width() || descriptor.height != expected.height() {
        return Err(format!(
            "Clip {} temporal source resolved to {}x{}, expected {}x{}",
            batch.placement().clip_id,
            descriptor.width,
            descriptor.height,
            expected.width(),
            expected.height()
        ));
    }
    if descriptor.color_space.working() != Some(color_context.working_color_space()) {
        return Err(format!(
            "Clip {} temporal source did not resolve to parent working-space image contract",
            batch.placement().clip_id
        ));
    }
    Ok((frame, source_resolution, source_to_display_affine))
}

pub(super) fn export_temporal_tile(
    frame: &CpuColorFrame,
    request: mondrian_effects::EffectTemporalFrameRequest,
    cancellation: &ExecutionCancellationToken,
) -> Result<EffectFrameTileF32, String> {
    EffectFrameTileF32::from_working_frame(
        frame.rgba_f32(),
        request,
        request.time().numerator(),
        &mut || {
            if cancellation.is_canceled() {
                return Err(mondrian_effects::EffectTemporalFrameProviderError::Canceled);
            }
            Ok(())
        },
    )
    .map_err(|error| error.to_string())
}

fn export_temporal_source_identity(
    context: &ExportFrameRenderContext<'_>,
    inputs: &ExportNodeInputs<'_>,
    batch: &TimelineTemporalDemandBatch,
    color_context: &ProgramColorContext,
) -> Result<EffectTemporalSourceIdentity, String> {
    let closure = inputs.closure();
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.export-temporal-source.v2");
    hasher.update(batch.graph().semantic_fingerprint());
    hasher.update(batch.placement().sequence_id.0.as_bytes());
    hasher.update(batch.placement().sequence_revision.get().to_le_bytes());
    hasher.update(batch.placement().clip_id.0.as_bytes());
    hasher.update(batch.placement().clip_time.numerator().to_le_bytes());
    hasher.update(batch.placement().clip_time.denominator().to_le_bytes());
    match batch.placement().endpoint {
        mondrian_core::timeline_data::TimelineClipEndpointContext::Ordinary => {
            hasher.update([0]);
        }
        mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionLeft {
            transition_id,
        } => {
            hasher.update([1]);
            hasher.update(transition_id.0.as_bytes());
        }
        mondrian_core::timeline_data::TimelineClipEndpointContext::TransitionRight {
            transition_id,
        } => {
            hasher.update([2]);
            hasher.update(transition_id.0.as_bytes());
        }
    }
    hasher.update(batch.execution_request().output_frame_seed().to_le_bytes());
    hasher.update(
        serde_json::to_vec(&color_context.working_color_space())
            .map_err(|error| error.to_string())?,
    );
    hasher
        .update(serde_json::to_vec(context.color_environment).map_err(|error| error.to_string())?);

    let mut programs = closure
        .nodes()
        .iter()
        .map(|node| {
            (
                node.sequence_id(),
                node.sequence_revision(),
                node.program().visual_author_fingerprint(),
                node.program().effect_registry_revision(),
            )
        })
        .collect::<Vec<_>>();
    programs.sort_by_key(|(sequence_id, revision, fingerprint, registry_revision)| {
        (
            sequence_id.to_string(),
            revision.get(),
            *fingerprint,
            *registry_revision,
        )
    });
    programs.dedup();
    for (sequence_id, revision, fingerprint, registry_revision) in programs {
        hasher.update(sequence_id.0.as_bytes());
        hasher.update(revision.get().to_le_bytes());
        hasher.update(fingerprint);
        hasher.update(registry_revision.to_le_bytes());
    }
    let mut media = context.media.iter().collect::<Vec<_>>();
    media.sort_by_key(|(asset_id, _)| asset_id.to_string());
    for (asset_id, dependency) in media {
        hasher.update(asset_id.0.as_bytes());
        hasher.update(serde_json::to_vec(dependency).map_err(|error| error.to_string())?);
    }
    for demand in batch.source_demands() {
        hasher.update(demand.effect_request.time().numerator().to_le_bytes());
        hasher.update(demand.effect_request.time().denominator().to_le_bytes());
        match &demand.source {
            TimelineTemporalSource::BasicTitle { title } => {
                let domain = batch
                    .title_image_domain()
                    .ok_or("temporal title identity lost its bound source domain")?;
                let materialization = inputs.node().materialization_contract();
                let request = mondrian_renderer::basic_title_raster_request_identity(
                    title,
                    materialization.author_resolution(),
                    materialization.title_safe_margin(),
                    domain.producer_resolution(),
                    inputs.node().color_context().working_color_space(),
                    materialization.sample_aspect_ratio(),
                );
                hasher.update([3]);
                hasher.update(request.digest());
                hasher.update(domain.font_fingerprint());
                for value in domain.image().origin() {
                    hasher.update(value.to_le_bytes());
                }
            }
            TimelineTemporalSource::Media {
                asset_id,
                source_sample,
                color_space_override,
                picture_overrides,
                alpha_interpretation,
                auto_tone_map,
            } => {
                hasher.update([0]);
                hasher.update(asset_id.0.as_bytes());
                hasher.update(source_sample.time().numerator().to_le_bytes());
                hasher.update(source_sample.time().denominator().to_le_bytes());
                hasher.update([match source_sample.boundary() {
                    mondrian_core::SourceSamplingBoundary::Covering => 0,
                    mondrian_core::SourceSamplingBoundary::StrictPredecessor => 1,
                }]);
                hasher.update(
                    serde_json::to_vec(color_space_override).map_err(|error| error.to_string())?,
                );
                hasher.update(
                    serde_json::to_vec(picture_overrides).map_err(|error| error.to_string())?,
                );
                hasher.update(
                    serde_json::to_vec(alpha_interpretation).map_err(|error| error.to_string())?,
                );
                hasher.update([u8::from(*auto_tone_map)]);
            }
            TimelineTemporalSource::NestedSequence {
                sequence_id,
                source_sample,
                color_processing,
            } => {
                hasher.update([1]);
                hasher.update(sequence_id.0.as_bytes());
                hasher.update(source_sample.time().numerator().to_le_bytes());
                hasher.update(source_sample.time().denominator().to_le_bytes());
                hasher.update([match source_sample.boundary() {
                    mondrian_core::SourceSamplingBoundary::Covering => 0,
                    mondrian_core::SourceSamplingBoundary::StrictPredecessor => 1,
                }]);
                hasher.update(
                    serde_json::to_vec(color_processing).map_err(|error| error.to_string())?,
                );
            }
            TimelineTemporalSource::SolidColor { color } => {
                hasher.update([2]);
                for component in [color.r, color.g, color.b, color.a] {
                    hasher.update(component.to_bits().to_le_bytes());
                }
            }
        }
    }
    Ok(EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(hasher.finalize().into()))
}
