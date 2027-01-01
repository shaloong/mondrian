use super::*;

pub(super) fn export_cpu_media_limit(
    node: &PreparedVisualFrameNode<PreparedExportNode>,
    element_index: usize,
    decode_limit: Option<Resolution>,
) -> Option<Resolution> {
    // A prepared heterogeneous route still owns its sealed source extent.
    if node
        .evaluation()
        .payload()
        .heterogeneous
        .iter()
        .any(|route| route.element_index == element_index)
    {
        Some(node.execution_resolution())
    } else {
        decode_limit
    }
}

pub(super) fn decode_export_media_plan(
    media_dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    decode_limit: Option<Resolution>,
    color_context: &ProgramColorContext,
    cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    route: ExportDecodedSourceRoute,
) -> Result<Arc<DecodedVideoLayer>, String> {
    let (key, request) = prepare_export_media_decode(
        media_dependencies,
        media,
        decode_limit,
        color_context,
        input_color_counts,
        route,
    )?;
    decode_export_picture(
        key,
        request,
        cache,
        stage_diagnostics,
        visual_session,
        cancellation,
        route,
        decode_limit,
        media.effect_graph.requires_processor_input_service(),
    )
}

pub(super) fn decode_export_picture(
    key: ExportDecodeCacheKey,
    request: ExportVideoLayerDecodeRequest<'_>,
    cache: &mut HashMap<ExportDecodeCacheKey, Arc<DecodedVideoLayer>>,
    stage_diagnostics: Option<&mut RenderColorStageDiagnostics>,
    visual_session: &mut ExportVisualRenderSession,
    cancellation: &ExecutionCancellationToken,
    route: ExportDecodedSourceRoute,
    decode_limit: Option<Resolution>,
    retain_temporal_working_sources: bool,
) -> Result<Arc<DecodedVideoLayer>, String> {
    let asset_id = request.asset_id;
    if let Some(decoded) = cache.get(&key) {
        if decoded.route() != route {
            return Err("Export decode cache route disagrees with its visual owner".to_owned());
        }
        if decoded.source_fingerprint != key.source_fingerprint
            || decoded.video_stream_index != key.video_stream_index
        {
            return Err(format!(
                "asset={} export decode cache evidence diverged from admitted source revision",
                asset_id
            ));
        }
        return Ok(Arc::clone(decoded));
    }
    let native_import_support = if route == ExportDecodedSourceRoute::GpuInput {
        visual_session
            .gpu_output
            .native_import_support(&mut visual_session.decode_context, &request)?
    } else {
        None
    };
    // Let a later processor request reuse this picture if Media selects the
    // same allocation again. Jobs without processor sources use no retention.
    let temporal_working_sources = (retain_temporal_working_sources
        && route == ExportDecodedSourceRoute::CpuWorking
        && visual_session.temporal_working_sources.max_bytes > 0)
        .then_some(&mut visual_session.temporal_working_sources);
    let original_extent = request.source_resolution;
    let decoded = decode_video_layer_scaled(
        request,
        ExportVideoLayerDecodeExecutionContext {
            native_import_support: native_import_support.as_ref(),
            color_session: visual_session.composite_scratch.color_execution_mut(),
            decode_context: &mut visual_session.decode_context,
            cancellation,
            route,
            temporal_working_sources,
        },
    )?;
    if decode_limit.is_none() && decoded.extent() != original_extent {
        return Err(format!(
            "asset={} ordered Export decoded {:?}, expected the frozen source grid {:?}",
            asset_id,
            decoded.extent(),
            original_extent
        ));
    }
    if decoded.source_fingerprint != key.source_fingerprint
        || decoded.video_stream_index != key.video_stream_index
    {
        return Err(format!(
            "asset={} export decode result did not prove the cache-authorizing source revision",
            asset_id
        ));
    }
    if let Some(diagnostics) = stage_diagnostics {
        diagnostics.accumulate(decoded.stage_diagnostics);
    }
    cache.insert(key, Arc::clone(&decoded));
    Ok(decoded)
}

pub(super) fn export_temporal_media_image_domain(
    media_dependencies: &HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    resolution: Resolution,
    color_context: &ProgramColorContext,
) -> Result<
    (EffectFrameExtent, mondrian_core::ImageSampling),
    mondrian_renderer::TimelineTemporalPreparationError,
> {
    let invalid =
        |reason: String| mondrian_renderer::TimelineTemporalPreparationError::SourceSampling {
            clip_id: media.placement.clip_id,
            reason,
        };
    let (_, request) = prepare_export_media_decode(
        media_dependencies,
        media,
        Some(resolution),
        color_context,
        None,
        ExportDecodedSourceRoute::CpuWorking,
    )
    .map_err(invalid)?;
    let (width, height) = mondrian_media::preview::fit_target_size(
        request.source_resolution.width,
        request.source_resolution.height,
        Some(request.decode_resolution.width),
        Some(request.decode_resolution.height),
    );
    let sampling = request
        .picture_geometry
        .image_sampling(Resolution { width, height })
        .map_err(|error| invalid(error.to_string()))?;
    Ok((EffectFrameExtent::new(width, height), sampling))
}

/// Freeze a source request without borrowing the active compositor Session.
/// Both planned materialization and late processor input use this same lowering.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_export_media_decode<'a>(
    media_dependencies: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    media: &TimelineMediaPlan,
    decode_limit: Option<Resolution>,
    color_context: &ProgramColorContext,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    route: ExportDecodedSourceRoute,
) -> Result<(ExportDecodeCacheKey, ExportVideoLayerDecodeRequest<'a>), String> {
    let (key, request) = prepare_export_picture_decode(
        media_dependencies,
        ExportPictureDecodeSource {
            asset_id: media.asset_id,
            source_sample: media.source_sample,
            alpha_interpretation: media.alpha_interpretation,
            color_space_override: media.color_space_override,
            auto_tone_map: media.auto_tone_map,
            pixel_aspect_ratio_override: media.pixel_aspect_ratio_override,
            field_order_override: media.field_order_override,
            unit: media.effect_graph.image_scale_requirement()
                == mondrian_effects::EffectImageScaleRequirement::Unit,
        },
        decode_limit,
        color_context,
        input_color_counts,
        route,
    )?;
    if let Some(evidence) = &media.analysis {
        let input = mondrian_renderer::clip_motion::ClipAnalysisInput::resolved(
            mondrian_effects::tracking::AnalysisSource {
                asset: key.asset_id,
                media: key.source_fingerprint,
                video_stream: key.video_stream_index,
            },
            key.source_contract,
            key.alpha_interpretation,
            &color_context.media_input(media.auto_tone_map),
            key.picture_geometry,
        );
        evidence.validate(&input).map_err(|error| {
            format!(
                "asset={} motion analysis: {error}; analyze again",
                media.asset_id
            )
        })?;
    }
    if media.effect_graph.analysis_sources().any(|source| {
        source.asset != key.asset_id
            || source.media != key.source_fingerprint
            || source.video_stream != key.video_stream_index
    }) {
        return Err(format!(
            "asset={} point tracking or stabilization analysis belongs to a different source revision or stream",
            media.asset_id
        ));
    }
    Ok((key, request))
}

pub(super) struct ExportPictureDecodeSource {
    pub(super) asset_id: AssetId,
    pub(super) source_sample: mondrian_core::SourceSampleTarget,
    pub(super) alpha_interpretation: AlphaInterpretation,
    pub(super) color_space_override: Option<ColorSpace>,
    pub(super) auto_tone_map: bool,
    pub(super) pixel_aspect_ratio_override: Option<mondrian_core::timeline_data::PixelAspectRatio>,
    pub(super) field_order_override: Option<mondrian_core::timeline_data::FieldOrder>,
    pub(super) unit: bool,
}

pub(super) fn prepare_export_picture_decode<'a>(
    media_dependencies: &'a HashMap<AssetId, crate::preset::ExportMediaDependency>,
    source: ExportPictureDecodeSource,
    decode_limit: Option<Resolution>,
    color_context: &ProgramColorContext,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
    route: ExportDecodedSourceRoute,
) -> Result<(ExportDecodeCacheKey, ExportVideoLayerDecodeRequest<'a>), String> {
    if source.unit && route != ExportDecodedSourceRoute::CpuWorking {
        return Err("Unit-scale media Effects require the complete CPU source route".to_owned());
    }
    let dependency = media_dependencies
        .get(&source.asset_id)
        .ok_or_else(|| format!("导出快照缺少素材依赖: {}", source.asset_id))?;
    let input_video_range = resolve_export_input_video_range(
        media_dependencies,
        source.asset_id,
        dependency.interpretation,
    );
    let source_preparation = resolve_export_source_preparation(
        ExportSourcePreparationRequest {
            route,
            asset_id: source.asset_id,
            color_space_override: source.color_space_override,
            auto_tone_map: source.auto_tone_map,
            dependency,
            input_video_range,
            color_context,
        },
        input_color_counts,
    )?;
    let ExportSourcePreparation { source_contract, preparation_intent, .. } = source_preparation;
    let source_resolution = dependency.source_resolution.ok_or_else(|| {
        format!(
            "asset={} export snapshot has no source extent",
            source.asset_id
        )
    })?;
    let picture_metadata = dependency.picture.ok_or_else(|| {
        format!(
            "asset={} export snapshot has no source picture interpretation",
            source.asset_id
        )
    })?;
    let picture_geometry = ResolvedPictureGeometry::resolve(
        source_resolution,
        picture_metadata,
        source.pixel_aspect_ratio_override,
        source.field_order_override,
    )
    .map_err(|error| {
        format!(
            "asset={} export picture interpretation is unsupported: {error}",
            source.asset_id
        )
    })?;
    let decode_resolution = if source.unit {
        source_resolution
    } else {
        decode_limit.unwrap_or(source_resolution)
    };
    // Keep the logical demand on the plan. The exact same physical sample
    // must reach both the decode cache and the decoder, including late taps.
    let timing = match dependency.picture_source_extent {
        Some(mondrian_timeline::PictureSourceExtent::Still) => {
            mondrian_media::preview::PictureDecodeTiming::Still
        }
        Some(mondrian_timeline::PictureSourceExtent::TimelineRange(_)) | None => {
            mondrian_media::preview::PictureDecodeTiming::Requested
        }
    };
    let request = ExportVideoLayerDecodeRequest {
        asset_id: source.asset_id,
        dependency,
        source_sample: timing.physical_sample(source.source_sample),
        decode_resolution,
        source_resolution,
        picture_geometry,
        source_color: source_contract,
        alpha_interpretation: source.alpha_interpretation,
        preparation_intent,
    };
    Ok((ExportDecodeCacheKey::new(&request, route)?, request))
}

/// Exact decode and renderer-preparation contract selected for one export source.
///
/// Keeping resolution behind this narrow Interface gives Preview-independent
/// Export callers one closed decision for color-managed, DataTexture, and
/// rejected inputs. Decode and cache code consume the result without
/// reinterpreting authored or probe evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExportSourcePreparation {
    pub(super) source_contract: PreviewSourceColorContract,
    pub(super) preparation_intent: SourceFramePreparationIntent,
    pub(super) resolution_source: InputColorResolutionSource,
}

pub(super) struct ExportSourcePreparationRequest<'a> {
    pub(super) asset_id: AssetId,
    pub(super) color_space_override: Option<ColorSpace>,
    pub(super) auto_tone_map: bool,
    pub(super) dependency: &'a crate::preset::ExportMediaDependency,
    pub(super) input_video_range: DecodedVideoRangeContract,
    pub(super) color_context: &'a ProgramColorContext,
    pub(super) route: ExportDecodedSourceRoute,
}

pub(super) fn resolve_export_source_preparation(
    request: ExportSourcePreparationRequest<'_>,
    input_color_counts: Option<&mut InputColorResolutionSourceCounts>,
) -> Result<ExportSourcePreparation, String> {
    let ExportSourcePreparationRequest {
        asset_id,
        color_space_override,
        auto_tone_map,
        dependency,
        input_video_range,
        color_context,
        route,
    } = request;
    let input_color_resolution =
        color_context.missing_metadata_policy().resolve_asset_input_decision(
            color_space_override,
            dependency.interpretation,
            dependency
                .color_diagnostic
                .as_ref()
                .and_then(mondrian_media::VideoColorDiagnostic::executable_color_space)
                .or_else(|| {
                    dependency
                        .source_video_stream
                        .as_ref()
                        .and_then(mondrian_media::VideoStreamInfo::executable_color_space)
                }),
            color_context.working_color_space(),
        );
    if let Some(counts) = input_color_counts {
        counts.record(input_color_resolution.source);
    }
    let (source_contract, preparation_intent) = match input_color_resolution.resolved {
        ResolvedInputColor::Color(color_space) => (
            SourceColorModule::decode_contract(
                color_space,
                input_video_range,
                input_color_resolution.source,
            ),
            SourceFramePreparationIntent::ColorManaged(match route {
                ExportDecodedSourceRoute::CpuWorking => {
                    SourceColorModule::cpu_intent(&color_context.media_input(auto_tone_map))
                }
                ExportDecodedSourceRoute::GpuInput => {
                    SourceColorModule::gpu_intent(&color_context.media_input(auto_tone_map))
                }
            }),
        ),
        ResolvedInputColor::Data => {
            let sampling = dependency
                .color_diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.sampling)
                .ok_or_else(|| {
                    format!(
                        "asset={} path={} data-texture export requires proven source sampling",
                        asset_id,
                        dependency.path.display()
                    )
                })?;
            if !sampling.pixel_format.is_rgb() {
                return Err(format!(
                    "asset={} path={} data-texture export requires RGB source sampling, got {:?}",
                    asset_id,
                    dependency.path.display(),
                    sampling.pixel_format
                ));
            }
            (
                PreviewSourceColorContract::data_texture(input_video_range),
                SourceFramePreparationIntent::data_texture(color_context.working_color_space()),
            )
        }
        ResolvedInputColor::Rejected => {
            let diagnostic = dependency
                .color_diagnostic
                .as_ref()
                .map(mondrian_media::VideoColorDiagnostic::summary)
                .unwrap_or_else(|| "unavailable".to_string());
            return Err(format!(
                "asset={} path={} missing color metadata rejected by sequence policy {:?}; resolution={:?} override={:?} detected={:?} working={:?}; {}",
                asset_id,
                dependency.path.display(),
                color_context.missing_metadata_policy(),
                input_color_resolution.source,
                input_color_resolution.override_color_space,
                input_color_resolution.executable_color_space,
                input_color_resolution.working_color_space,
                diagnostic
            ));
        }
    };
    let source_contract = dependency
        .source_video_stream
        .as_ref()
        .map_or(source_contract, |stream| {
            source_contract.with_video_stream_sampling(stream)
        })
        .with_matrix_interpretation(dependency.interpretation.matrix);
    Ok(ExportSourcePreparation {
        source_contract,
        preparation_intent,
        resolution_source: input_color_resolution.source,
    })
}

pub(super) fn render_export_basic_title_plan(
    visual_session: &mut ExportVisualRenderSession,
    materialization: PreparedVisualMaterializationContract,
    title: &TimelineBasicTitlePlan,
    width: u32,
    height: u32,
    working_color_space: WorkingColorSpace,
) -> Result<ResolvedExportTitle, String> {
    let target_resolution = mondrian_core::Resolution { width, height };
    let author_resolution = materialization.author_resolution();
    let raster = visual_session
        .title_rasterizer
        .rasterize(
            &title.title,
            author_resolution,
            materialization.title_safe_margin(),
            target_resolution,
            working_color_space,
            materialization.sample_aspect_ratio(),
        )
        .map_err(|error| format!("Basic Title generation failed closed: {error}"))?;
    let transform = project_basic_title_transform(
        title.transform,
        raster.sampled_source_to_author(),
        author_resolution,
        target_resolution,
    )
    .ok_or_else(|| "Basic Title export transform geometry is invalid".to_owned())?;
    let source_geometry = Some(raster.metadata());
    Ok(ResolvedExportTitle {
        frame: raster.into_frame(),
        transform,
        source_geometry,
    })
}
