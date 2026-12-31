//! Execute only the stage times actually selected by the current Map. Range
//! capture retains immutable programs and source descriptors, never a span
//! of pre-decoded pictures or every intervening frame.
use super::*;
use mondrian_renderer::{
    register_timeline_auxiliary_raster, time_displacement_host::PreparedDisplacementDemand,
};
use std::{collections::BTreeSet, sync::OnceLock};

type Node = PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>;

pub(in crate::app::preview_timeline_execution) fn has_displacement(node: &Node) -> bool {
    node.auxiliary_visual_sources()
        .iter()
        .any(|(_, source)| matches!(source, PreparedAuxiliaryVisualSource::TimeDisplacement(_)))
}

pub(in crate::app::preview_timeline_execution) struct SparseRange {
    owner: OrderedPreview,
    sources: OnceLock<OrderedPreviewSources>,
}

impl SparseRange {
    pub(in crate::app::preview_timeline_execution) fn capture(
        graph: PreviewTimelineGraph<'_>,
        request: &PreviewTimelineFrameRequest<'_>,
    ) -> Result<Self, PreviewTimelineAbort> {
        Ok(Self {
            owner: OrderedPreview::capture(graph, request, request.frame.max(0))?,
            sources: OnceLock::new(),
        })
    }
    pub(in crate::app::preview_timeline_execution) fn freeze(
        &self,
        capture: impl FnOnce(&BTreeSet<AssetId>) -> Result<OrderedPreviewSources, PreviewUnavailability>,
    ) -> Result<(), PreviewUnavailability> {
        if self.sources.get().is_none() {
            self.sources
                .set(capture(self.owner.media_assets())?)
                .map_err(|_| unavailable("sparse stage sources were captured twice"))?;
        }
        Ok(())
    }
    pub(in crate::app::preview_timeline_execution) fn session(&self) -> RangeSession<'_> {
        RangeSession {
            owner: &self.owner,
            sources: self.sources.get(),
            active: &[],
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app::preview_timeline_execution) struct RangeSession<'a> {
    pub(super) owner: &'a OrderedPreview,
    pub(super) sources: Option<&'a OrderedPreviewSources>,
    pub(super) active: &'a [(
        SequenceId,
        mondrian_core::ClipId,
        mondrian_effects::EffectStageOrigin,
    )],
}

impl RangeSession<'_> {
    // The same owner prepares both the entering image and the scattered
    // sample prefixes. Resolution, title metadata, sequence revisions and
    // media decode keys therefore come from a single frozen authority.
    fn reference<M, T>(
        self,
        execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, M, T>,
        node: &Node,
        input: &PreparedClipEffectInputSample,
    ) -> Result<MediaPreviewFrame, PreviewTimelineAbort> {
        let stage = (
            node.sequence_id(),
            input.sample().placement().clip_id,
            input.origin(),
        );
        if self.active.len() >= mondrian_timeline::sequence::MAX_NESTED_SEQUENCE_RENDER_DEPTH
            || self.active.contains(&stage)
        {
            return Err(history_error(
                "time displacement re-entered an active input stage",
            ));
        }
        let mut active = self.active.to_vec();
        active.push(stage);
        let scratch = execution.scratch;
        let mut transport = match (self.sources, execution.processor_client.as_deref_mut()) {
            (Some(sources), Some(client)) => Some(OrderedTransport {
                client,
                control: &mut *execution.control,
                calibration: RefCell::new(sources.calibration.clone()),
                views: Default::default(),
            }),
            (None, _) => None,
            _ => {
                return Err(history_error(
                    "sparse stage media dispatcher is unavailable",
                ))
            }
        };
        let reference = clean_plate::prepare_reference(
            scratch,
            &mut |request, validated| match validated {
                Some(key) => Ok(key.clone()),
                None => self
                    .sources
                    .ok_or_else(|| unavailable("missing sparse media snapshot"))?
                    .media_key(request),
            },
            &mut |owner, sample| {
                let frame = self
                    .owner
                    .prepare_sample(
                        owner,
                        owner.position(),
                        Some(sample),
                        self.sources,
                        scratch,
                        transport.as_mut(),
                    )?
                    .admit(scratch, None)?;
                if let Some(context) = &frame.projection {
                    context.validate().map_err(|e| e.unavailability())?;
                }
                let demands = collect_prepared_visual_source_demands(&frame.closure)?;
                Ok(clean_plate::ReferenceSources {
                    projection: frame.projection,
                    closure: Arc::new(frame.closure),
                    sources: frame.sources,
                    demands,
                })
            },
            node,
            input,
        )?;
        drop(transport);
        let frame = reference.render(
            scratch,
            execution.processor_client.as_deref_mut(),
            execution.reference_titles,
            execution.blocked,
            Some(RangeSession {
                active: &active,
                owner: self.owner,
                sources: self.sources,
            }),
            execution.control,
        )?;
        reference.record_evidence(
            execution
                .plates
                .ok_or_else(|| history_error("displacement source evidence unavailable"))?,
            scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes / 8,
        )?;
        Ok(frame)
    }
}

fn map<M, T>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, M, T>,
    inputs: &PreviewNodeInputs<'_>,
    demand: &PreparedDisplacementDemand,
    limit: u64,
    identity: &mut PreviewSemanticIdentityBuilder,
) -> Result<CpuColorFrame, PreviewTimelineAbort> {
    let node = inputs.node();
    let key = demand.map_key();
    let space = node.color_context().working_color_space();
    let (frame, domain) = if let Some(request) = temporal_preview_asset_request(node, key)? {
        let plan = execution
            .sources
            .auxiliary
            .get(&request)
            .ok_or_else(|| history_error("missing displacement Asset binding"))?;
        plan.validated_key.hash(identity);
        match &plan.media_request {
            Some(media) => match execution.sources.media.get(media) {
                Some(PreviewTimelineMediaFrame::Ready(frame))
                    if frame.presentation_quality() == FramePresentationQuality::Ready
                        && frame.source_key() == Some(&plan.validated_key) =>
                {
                    (
                        Some(frame),
                        frame.cpu_image_domain().ok_or_else(|| {
                            history_error("displacement Asset has no exact image grid")
                        })?,
                    )
                }
                _ => {
                    return Err(history_error(
                        "displacement Asset is not an exact Ready picture",
                    ))
                }
            },
            None if plan.time.source_sample.is_none() => {
                let resolution = plan.validated_key.residency_resolution();
                let sampling = plan
                    .validated_key
                    .picture_geometry
                    .image_sampling(resolution)
                    .map_err(|e| history_error(e.to_string()))?;
                (
                    None,
                    (
                        EffectFrameExtent::new(resolution.width, resolution.height),
                        sampling,
                    ),
                )
            }
            None => return Err(history_error("displacement Asset lost its decode request")),
        }
    } else {
        let (evidence, child) = prepared_auxiliary_visual_evidence(inputs.closure(), node, key)?;
        let frame = match (child, inputs.auxiliary_output(key)) {
            (None, _) => None,
            (Some(_), Some(PreparedPreviewVisualOutput::Nested(frame)))
                if frame.presentation_quality() == FramePresentationQuality::Ready =>
            {
                Some(frame)
            }
            _ => {
                return Err(history_error(
                    "displacement map requires an exact child picture",
                ))
            }
        };
        (
            frame,
            frame.and_then(MediaPreviewFrame::cpu_image_domain).unwrap_or(evidence.domain),
        )
    };
    let (extent, sampling) = domain;
    let bytes = u64::from(extent.width())
        .checked_mul(u64::from(extent.height()))
        .and_then(|pixels| pixels.checked_mul(if frame.is_some() { 32 } else { 16 }));
    if !bytes.is_some_and(|required| required <= limit) {
        return Err(history_error(
            "displacement map exceeds the active Preview grant",
        ));
    }
    let working = frame
        .map(|frame| {
            frame.identity().hash(identity);
            frame
                .working_frame_with_session(execution.scratch.borrow_mut().color_execution_mut())
                .map(|value| value.frame)
                .map_err(|e| history_error(e.to_string()))
        })
        .transpose()?;
    if let Some(value) = &working {
        let view = mondrian_renderer::timeline_auxiliary_frame_view(value);
        if value.rgba_f32().color_space != space || (view.extent(), view.sampling()) != domain {
            return Err(history_error(
                "displacement map contradicts the admitted image domain",
            ));
        }
    }
    register_timeline_auxiliary_raster(working.as_ref(), extent, sampling, space, execution.control)
        .map_err(|e| history_error(e.to_string()))
}

pub(in crate::app::preview_timeline_execution) fn materialize_displacements<M, T>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, M, T>,
    inputs: &PreviewNodeInputs<'_>,
    resolved: &mut ResolvedNodeAuxiliaries,
) -> Result<(), PreviewTimelineAbort> {
    let node = inputs.node();
    if !has_displacement(node) {
        return Ok(());
    }
    let range = execution
        .range
        .ok_or_else(|| history_error("time displacement has no captured source range"))?;
    let scratch = execution.scratch;
    let cancellation = node.evaluation().execution_request().cancellation();
    let limit = scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes;
    let mut available = inputs
        .retained_outputs()
        .filter_map(|output| match output {
            PreparedPreviewVisualOutput::Nested(frame) => Some(frame),
            _ => None,
        })
        .chain(resolved.values())
        .try_fold(limit, |limit, frame| {
            limit.checked_sub(frame.reserved_cpu_bytes() as u64)
        })
        .ok_or_else(|| history_error("retained Preview pictures exceed the displacement grant"))?;
    for (key, source) in node.auxiliary_visual_sources() {
        let PreparedAuxiliaryVisualSource::TimeDisplacement(demand) = source else {
            continue;
        };
        let mut identity =
            PreviewSemanticIdentityBuilder::new(b"mondrian.preview.time-displacement.v1");
        node.time().hash(&mut identity);
        key.hash(&mut identity);
        demand.hash(&mut identity);
        let picture = map(execution, inputs, demand, available, &mut identity)?;
        let grant = available
            .checked_sub(size_of_val(picture.rgba_f32().data.as_slice()) as u64)
            .ok_or_else(|| history_error("displacement map exceeds the Preview grant"))?;
        let output = demand
            .render_cpu(
                node.program(),
                &picture,
                node.color_context().working_color_space(),
                grant,
                || cancellation.is_canceled(),
                |input, held| {
                    let limit = grant
                        .checked_sub(held)
                        .ok_or("sparse Preview references exceed the remaining grant")?;
                    clean_plate::with_cpu_limit(scratch, limit, || {
                        execution.control.check().map_err(|e| history_error(e.to_string()))?;
                        let frame = range.reference(execution, node, input)?;
                        if frame.presentation_quality() != FramePresentationQuality::Ready {
                            return Err(history_error("displacement needs an exact sampled stage"));
                        }
                        input.sample().placement().clip_time.hash(&mut identity);
                        frame.identity().hash(&mut identity);
                        frame
                            .working_frame_with_session(scratch.borrow_mut().color_execution_mut())
                            .map(|result| result.frame)
                            .map_err(|e| history_error(e.to_string()))
                    })
                    .map_err(|e| format!("{e:?}"))
                },
            )
            .map_err(history_error)?;
        let resolution = Resolution {
            width: output.rgba_f32().width,
            height: output.rgba_f32().height,
        };
        let frame = MediaPreviewFrame::from_working(
            output,
            resolution,
            identity.finish_identity(),
            FramePresentationQuality::Ready,
            PreviewDecodeExecutionSummary::default(),
        )
        .with_cross_call_reuse(false);
        available = available
            .checked_sub(frame.reserved_cpu_bytes() as u64)
            .ok_or_else(|| history_error("displacement output exceeds the active Preview grant"))?;
        if resolved.insert(*key, frame).is_some() {
            return Err(history_error("duplicate displacement binding"));
        }
    }
    Ok(())
}
