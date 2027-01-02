//! Source-ready auxiliary preparation bounds, before any child or plugin DSP.

use super::*;

type ImageDomain = (EffectFrameExtent, mondrian_core::ImageSampling);

pub(super) struct PreparedAuxiliaryWorkingSet {
    pub(super) working_bytes: usize,
    pub(super) retained_temporal_bytes: Option<usize>,
}

pub(super) fn estimate_prepared_auxiliary_working_set(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    sources: &PreviewSourcePreparation,
) -> Result<PreparedAuxiliaryWorkingSet, PreviewUnavailability> {
    let mut peak = 0usize;
    let mut retained_history_growth = 0usize;
    let mut retained_temporal_bytes = Some(0usize);
    for node in closure.nodes() {
        let resolution = node.execution_resolution();
        let canvas = (
            EffectFrameExtent::new(resolution.width, resolution.height),
            node.materialization_contract()
                .image_sampling(resolution)
                .map_err(|error| refused(error.to_string()))?,
        );
        if node.clip_effect_input().is_some() {
            let (extent, _) = effect_input_domain(closure, node, sources)?;
            let pixels = |extent: EffectFrameExtent| {
                (extent.width() as usize)
                    .checked_mul(extent.height() as usize)
                    .ok_or_else(|| refused("historical input size overflowed"))
            };
            let growth = pixels(extent)?
                .saturating_sub(pixels(canvas.0)?)
                .checked_mul(std::mem::size_of::<[f32; 4]>())
                .ok_or_else(|| refused("historical input size overflowed"))?;
            retained_history_growth = retained_history_growth
                .checked_add(growth)
                .ok_or_else(|| refused("historical input size overflowed"))?;
        }
        let mut local = 0usize;
        let mut registered = HashSet::new();
        let mut observe = |placement,
                           graph: &Arc<CompiledEffectGraph>,
                           primary: ImageDomain|
         -> Result<(), PreviewUnavailability> {
            for spec in graph.auxiliary_inputs() {
                let key = PreparedVisualAuxiliaryKey::for_slot(graph, placement, spec.slot())
                    .ok_or_else(|| refused("auxiliary budget lost its frozen source binding"))?;
                let PreparedVisualAuxiliaryAddress::Authored(
                    reference @ VisualSourceReference::Asset { .. },
                ) = key.address
                else {
                    if matches!(key.address, PreparedVisualAuxiliaryAddress::DataPlane(_)) {
                        // Its worker reserves and commits the actual plane capacity.
                        // The static CPU/GPU registration only borrows that storage.
                        native_plane::domain(sources, node, key)?;
                        continue;
                    }
                    if matches!(
                        key.address,
                        PreparedVisualAuxiliaryAddress::CleanPlate
                            | PreparedVisualAuxiliaryAddress::TimeDisplacement
                    ) {
                        let bytes =
                            super::super::preview_auxiliary::visual_auxiliary_working_bytes(
                                spec.role(),
                                primary,
                                primary,
                                true,
                            )
                            .map_err(|error| error.unavailability())?;
                        local = local
                            .checked_add(bytes)
                            .ok_or_else(|| refused("Clean Plate working pixel size overflowed"))?;
                        continue;
                    }
                    let (evidence, child) = prepared_auxiliary_visual_evidence(closure, node, key)?;
                    let domain =
                        if matches!(key.address, PreparedVisualAuxiliaryAddress::InputHistory(_)) {
                            let child =
                                child.and_then(|child| closure.node(child)).ok_or_else(|| {
                                    refused("historical source has no prepared child")
                                })?;
                            effect_input_domain(closure, child, sources)?
                        } else {
                            evidence.domain
                        };
                    let bytes = super::super::preview_auxiliary::visual_auxiliary_working_bytes(
                        spec.role(),
                        primary,
                        domain,
                        child.is_some(),
                    )
                    .map_err(|error| error.unavailability())?;
                    local = local
                        .checked_add(bytes)
                        .ok_or_else(|| refused("auxiliary working pixel size overflowed"))?;
                    continue;
                };
                let request = PreviewAuxiliaryAssetRequest {
                    reference,
                    sequence_time: node.time(),
                    target_resolution: resolution,
                    input_color: node.color_context().media_input(false),
                };
                let plan = sources
                    .auxiliary
                    .get(&request)
                    .ok_or_else(|| refused("auxiliary budget lost its original source plan"))?;
                let frame = match &plan.media_request {
                    Some(request) => match sources.media.get(request) {
                        Some(PreviewTimelineMediaFrame::Ready(frame)) => Some(frame),
                        _ => {
                            return Err(refused(
                                "auxiliary budget requires the original Ready source",
                            ))
                        }
                    },
                    None => None,
                };
                let registration = super::super::preview_auxiliary::plan_auxiliary_registration(
                    plan,
                    frame,
                    spec.role(),
                    primary,
                    request.input_color.working_color_space,
                )
                .map_err(|error| error.unavailability())?;
                if registered.insert(registration.key) {
                    let bytes =
                        registration.working_bytes().map_err(|error| error.unavailability())?;
                    local = local
                        .checked_add(bytes)
                        .ok_or_else(|| refused("auxiliary working pixel size overflowed"))?;
                }
            }
            Ok(())
        };
        for element in &node.evaluation().plan().elements {
            match element {
                TimelineRenderPlanElement::Media(value) => observe(
                    Some(value.placement),
                    &value.effect_graph,
                    media_domain(closure.root(), node, value, sources, canvas)?,
                )?,
                TimelineRenderPlanElement::SolidColor(value) => {
                    observe(Some(value.placement), &value.effect_graph, canvas)?
                }
                TimelineRenderPlanElement::Adjustment(value) => {
                    observe(Some(value.placement), &value.effect_graph, canvas)?
                }
                TimelineRenderPlanElement::TimelineGrade(value) => {
                    observe(None, &value.effect_graph, canvas)?
                }
                TimelineRenderPlanElement::BasicTitle(value) => observe(
                    Some(value.placement),
                    &value.effect_graph,
                    title_domain(node, value, sources, canvas)?,
                )?,
                TimelineRenderPlanElement::NestedSequence(value) => observe(
                    Some(value.placement),
                    &value.effect_graph,
                    nested_domain(closure, node, value.placement, canvas, &value.effect_graph)?,
                )?,
                TimelineRenderPlanElement::RegisteredTransition(_) => {}
                TimelineRenderPlanElement::CrossDissolve(value) => {
                    for input in [&value.left, &value.right] {
                        match input {
                            TimelineTransitionInputPlan::Transparent => {}
                            TimelineTransitionInputPlan::Media(value) => observe(
                                Some(value.placement),
                                &value.effect_graph,
                                media_domain(closure.root(), node, value, sources, canvas)?,
                            )?,
                            TimelineTransitionInputPlan::SolidColor(value) => {
                                observe(Some(value.placement), &value.effect_graph, canvas)?
                            }
                            TimelineTransitionInputPlan::BasicTitle(value) => observe(
                                Some(value.placement),
                                &value.effect_graph,
                                title_domain(node, value, sources, canvas)?,
                            )?,
                            TimelineTransitionInputPlan::NestedSequence(value) => observe(
                                Some(value.placement),
                                &value.effect_graph,
                                nested_domain(
                                    closure,
                                    node,
                                    value.placement,
                                    canvas,
                                    &value.effect_graph,
                                )?,
                            )?,
                        }
                    }
                }
            }
        }
        for batch in node.evaluation().temporal_batches() {
            retained_temporal_bytes = retained_temporal_bytes
                .and_then(|bytes| bytes.checked_add(batch.effect_demands().coverage_bytes()));
            let request = batch.execution_request();
            let primary = (request.frame_extent(), request.sampling());
            batch.visit_auxiliary_demands(
                |key, graph, _| {
                    let spec = graph
                        .auxiliary_inputs()
                        .iter()
                        .find(|spec| spec.slot() == key.slot)
                        .ok_or_else(|| refused("temporal auxiliary budget lost its slot"))?;
                    let (domain, has_pixels) = if matches!(
                        key.address,
                        PreparedVisualAuxiliaryAddress::CleanPlate
                            | PreparedVisualAuxiliaryAddress::TimeDisplacement
                    ) {
                        (primary, true)
                    } else if matches!(key.address, PreparedVisualAuxiliaryAddress::DataPlane(_)) {
                        (native_plane::domain(sources, node, key)?, true)
                    } else if let Some(frame) = ready_fixed_grain_picture(sources, node, key)? {
                        (
                            frame.cpu_image_domain().ok_or_else(|| {
                                refused("fixed grain sample requires its CPU grid")
                            })?,
                            true,
                        )
                    } else if let Some(request) = temporal_preview_asset_request(node, key)? {
                        let plan = sources.auxiliary.get(&request).ok_or_else(|| {
                            refused("temporal auxiliary budget lost its Asset plan")
                        })?;
                        match &plan.media_request {
                            Some(media) => match sources.media.get(media) {
                                Some(PreviewTimelineMediaFrame::Ready(frame)) => (
                                    frame.cpu_image_domain().ok_or_else(|| {
                                        refused("temporal auxiliary requires a CPU grid")
                                    })?,
                                    true,
                                ),
                                _ => {
                                    return Err(refused(
                                        "temporal auxiliary budget lost its ready Asset",
                                    ))
                                }
                            },
                            None => (primary, false),
                        }
                    } else {
                        let (evidence, child) =
                            prepared_auxiliary_visual_evidence(closure, node, key)?;
                        let domain = if matches!(
                            key.address,
                            PreparedVisualAuxiliaryAddress::InputHistory(_)
                        ) {
                            let child = child
                                .and_then(|child| closure.node(child))
                                .ok_or_else(|| refused("temporal historical input has no child"))?;
                            effect_input_domain(closure, child, sources)?
                        } else {
                            evidence.domain
                        };
                        (domain, child.is_some())
                    };
                    let charge =
                        if matches!(key.address, PreparedVisualAuxiliaryAddress::DataPlane(_)) {
                            // Source is already leased. The temporal copy below is separate.
                            0
                        } else {
                            super::super::preview_auxiliary::visual_auxiliary_working_bytes(
                                spec.role(),
                                primary,
                                domain,
                                has_pixels,
                            )
                            .map_err(|error| error.unavailability())?
                        };
                    let (registered, _) =
                        mondrian_renderer::timeline_auxiliary_registration_geometry(
                            spec.role(),
                            primary,
                            domain,
                        );
                    let copy = (registered.0.width() as usize)
                        .checked_mul(registered.0.height() as usize)
                        .and_then(|pixels| pixels.checked_mul(std::mem::size_of::<[f32; 4]>()))
                        .ok_or_else(|| refused("temporal auxiliary raster size overflowed"))?;
                    retained_temporal_bytes =
                        retained_temporal_bytes.and_then(|bytes| bytes.checked_add(copy));
                    local = local
                        .checked_add(copy)
                        .and_then(|local| local.checked_add(charge))
                        .ok_or_else(|| refused("temporal auxiliary budget overflowed"))?;
                    Ok(())
                },
                |_| refused("temporal auxiliary budget lost its binding"),
            )?;
        }
        // Each child composite retires its registered planes before the next
        // node runs. Retained child outputs are in the existing closure bound.
        peak = peak.max(local);
    }
    let working_bytes = peak
        .checked_add(retained_history_growth)
        .ok_or_else(|| refused("auxiliary working pixel size overflowed"))?;
    Ok(PreparedAuxiliaryWorkingSet { working_bytes, retained_temporal_bytes })
}

fn refused(detail: impl Into<String>) -> PreviewUnavailability {
    PreviewUnavailability::blocked(PreviewOutputStage::InputAdaptation, detail.into())
}

fn effect_input_domain(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    sources: &PreviewSourcePreparation,
) -> Result<ImageDomain, PreviewUnavailability> {
    let resolution = node.execution_resolution();
    let canvas = (
        EffectFrameExtent::new(resolution.width, resolution.height),
        node.materialization_contract()
            .image_sampling(resolution)
            .map_err(|error| refused(error.to_string()))?,
    );
    let [element] = node.evaluation().plan().elements.as_slice() else {
        return Err(refused("historical input has no single source layer"));
    };
    if let [batch] = node.evaluation().temporal_batches() {
        let request = batch.execution_request();
        return Ok((request.frame_extent(), request.sampling()));
    }
    let (graph, (extent, sampling)) = match element {
        TimelineRenderPlanElement::Media(media) => {
            let request = preview_timeline_media_request(media, node, closure.root())
                .map_err(preview_route_unavailability)?;
            let Some(PreviewTimelineMediaFrame::Ready(frame)) = sources.media.get(&request) else {
                return Err(refused(
                    "historical input budget lost its original Ready media",
                ));
            };
            let domain = frame
                .cpu_image_domain()
                .ok_or_else(|| refused("historical input requires a CPU media grid"))?;
            (&media.effect_graph, domain)
        }
        TimelineRenderPlanElement::BasicTitle(title) => {
            let request = preview_timeline_title_request(
                node.materialization_contract(),
                &title.title,
                resolution,
                node.color_context().working_color_space(),
            );
            let Some(PreviewTimelineTitleFrame::Ready(frame)) =
                sources.titles.get(&request.identity())
            else {
                return Err(refused(
                    "historical input budget lost its original Ready title",
                ));
            };
            let frame = frame.frame().rgba_f32();
            (
                &title.effect_graph,
                (
                    EffectFrameExtent::new(frame.width, frame.height),
                    frame.sampling,
                ),
            )
        }
        TimelineRenderPlanElement::SolidColor(solid) => (&solid.effect_graph, canvas),
        TimelineRenderPlanElement::NestedSequence(nested) => {
            let child = node
                .nested_child(nested.placement, PreparedVisualNestedSample::Current)
                .and_then(|child| closure.node(child))
                .ok_or_else(|| refused("historical input lost its nested source"))?;
            let resolution = child.execution_resolution();
            let sampling = child
                .materialization_contract()
                .image_sampling(resolution)
                .map_err(|error| refused(error.to_string()))?;
            (
                &nested.effect_graph,
                (
                    EffectFrameExtent::new(resolution.width, resolution.height),
                    sampling,
                ),
            )
        }
        _ => return Err(refused("unsupported source in historical input budget")),
    };
    let bounds = graph
        .output_raster_bounds(extent)
        .map_err(|error| refused(format!("{error:?}")))?;
    Ok((bounds.extent(), sampling))
}

fn media_domain(
    root: PreparedVisualFrameNodeId,
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    media: &TimelineMediaPlan,
    sources: &PreviewSourcePreparation,
    canvas: ImageDomain,
) -> Result<ImageDomain, PreviewUnavailability> {
    if media.effect_graph.auxiliary_inputs().is_empty() {
        return Ok(canvas);
    }
    let request =
        preview_timeline_media_request(media, node, root).map_err(preview_route_unavailability)?;
    match sources.media.get(&request) {
        Some(PreviewTimelineMediaFrame::Ready(frame)) => frame
            .spatial_image_domain()
            .ok_or_else(|| refused("auxiliary primary budget requires the actual media domain")),
        _ => Err(refused(
            "auxiliary primary budget lost its original Ready media",
        )),
    }
}

fn title_domain(
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    title: &TimelineBasicTitlePlan,
    sources: &PreviewSourcePreparation,
    canvas: ImageDomain,
) -> Result<ImageDomain, PreviewUnavailability> {
    if title.effect_graph.auxiliary_inputs().is_empty() {
        return Ok(canvas);
    }
    let request = preview_timeline_title_request(
        node.materialization_contract(),
        &title.title,
        node.execution_resolution(),
        node.color_context().working_color_space(),
    );
    match sources.titles.get(&request.identity()) {
        Some(PreviewTimelineTitleFrame::Ready(frame)) => {
            let frame = frame.frame().rgba_f32();
            Ok((
                EffectFrameExtent::new(frame.width, frame.height),
                frame.sampling,
            ))
        }
        _ => Err(refused(
            "auxiliary primary budget lost its original Ready title",
        )),
    }
}

fn nested_domain(
    closure: &PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
    node: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
    placement: TimelineClipExecutionRef,
    canvas: ImageDomain,
    graph: &CompiledEffectGraph,
) -> Result<ImageDomain, PreviewUnavailability> {
    if graph.auxiliary_inputs().is_empty() {
        return Ok(canvas);
    }
    let child = node
        .nested_child(placement, PreparedVisualNestedSample::Current)
        .and_then(|child| closure.node(child))
        .ok_or_else(|| refused("auxiliary primary budget lost its frozen nested binding"))?;
    let resolution = child.execution_resolution();
    Ok((
        EffectFrameExtent::new(resolution.width, resolution.height),
        child
            .materialization_contract()
            .image_sampling(resolution)
            .map_err(|error| refused(error.to_string()))?,
    ))
}
