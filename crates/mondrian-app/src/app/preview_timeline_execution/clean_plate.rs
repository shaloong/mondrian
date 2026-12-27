//! Prepare frozen reference addresses and resolve one reference root at a time.

use mondrian_core::TimelineTime;
use mondrian_effects::{EffectProcessorControl, EffectTemporalExecutionError};
use mondrian_renderer::clean_plate::{
    CleanPlateCaptureGrant, CleanPlateGrid, CleanPlateReductionBackend, CleanPlateReductionRequest,
    PreparedCleanPlateDemand,
};

use super::*;
use crate::app::preview_access_mode::MediaPreviewKey;

type Closure = PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>;
type Node = PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>;
type Stage = (
    SequenceId,
    mondrian_core::ClipId,
    mondrian_effects::EffectStageOrigin,
);

pub(crate) type FreezeMedia<'a> = dyn FnMut(
        &PreviewTimelineMediaRequest,
        Option<&MediaPreviewKey>,
    ) -> Result<MediaPreviewKey, PreviewUnavailability>
    + 'a;
pub(super) type ResolvedPlates = HashMap<PreparedVisualAuxiliaryKey, MediaPreviewFrame>;

pub(crate) trait ReferenceMedia {
    fn fetch(
        &self,
        keys: &[MediaPreviewKey],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError>;
}

impl<F> ReferenceMedia for RefCell<F>
where
    F: FnMut(
        &[MediaPreviewKey],
        &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError>,
{
    fn fetch(
        &self,
        keys: &[MediaPreviewKey],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError> {
        (self.borrow_mut())(keys, control)
    }
}

#[derive(Default)]
pub(super) struct Plan {
    plates: HashMap<(PreparedVisualFrameNodeId, PreparedVisualAuxiliaryKey), Plate>,
}

/// Frozen inputs required to validate a computed window before a cache hit or
/// publication. It owns source facts even after each reference raster retires.
#[derive(Default)]
pub(crate) struct CleanPlateSourceEvidence {
    pub(crate) media: Vec<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    pub(crate) auxiliary: HashMap<PreviewAuxiliaryAssetRequest, PreviewAuxiliaryAssetPlan>,
    pub(crate) unavailable_auxiliary: HashSet<PreviewAuxiliaryAssetRequest>,
    pub(crate) sequences: HashSet<(SequenceId, mondrian_core::SequenceRevision)>,
}

impl std::fmt::Debug for CleanPlateSourceEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanPlateSourceEvidence")
            .field("media", &self.media.len())
            .field("auxiliary", &self.auxiliary.len())
            .field("unavailable_auxiliary", &self.unavailable_auxiliary.len())
            .field("sequences", &self.sequences.len())
            .finish()
    }
}

impl Plan {
    pub(super) fn is_empty(&self) -> bool {
        self.plates.is_empty()
    }

    pub(super) fn evidence(&self) -> Option<Arc<CleanPlateSourceEvidence>> {
        if self.is_empty() {
            return None;
        }
        let mut evidence = CleanPlateSourceEvidence::default();
        self.collect_evidence(&mut evidence, &mut HashSet::new());
        Some(Arc::new(evidence))
    }

    fn collect_evidence(
        &self,
        evidence: &mut CleanPlateSourceEvidence,
        seen_media: &mut HashSet<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    ) {
        for plate in self.plates.values() {
            for reference in plate.references.values() {
                evidence.sequences.extend(
                    reference
                        .closure
                        .nodes()
                        .iter()
                        .map(|node| (node.sequence_id(), node.sequence_revision())),
                );
                evidence.auxiliary.extend(reference.sources.auxiliary.clone());
                evidence
                    .unavailable_auxiliary
                    .extend(reference.sources.unavailable_auxiliary.iter().cloned());
                for (request, key) in &reference.media {
                    if reference.sources.auxiliary.values().any(|plan| {
                        plan.media_request.as_ref() == Some(request) && &plan.validated_key == key
                    }) {
                        continue;
                    }
                    let mut request = request.clone();
                    request.cpu_working_required = true;
                    let binding = (request, key.clone());
                    if seen_media.insert(binding.clone()) {
                        evidence.media.push(binding);
                    }
                }
                reference.plates.collect_evidence(evidence, seen_media);
            }
        }
    }

    pub(super) fn collect_processor_source_bindings(
        &self,
        bindings: &mut Vec<ProcessorMediaBinding>,
    ) -> Result<(), PreviewUnavailability> {
        for plate in self.plates.values() {
            for reference in plate.references.values() {
                PreparedPreviewTimelineWork::collect_processor_source_bindings(
                    &reference.closure,
                    |request| {
                        reference
                            .media
                            .iter()
                            .find_map(|(candidate, key)| (candidate == request).then_some(key))
                            .or_else(|| {
                                reference
                                    .sources
                                    .media
                                    .get(request)
                                    .and_then(ready_preview_media_key)
                            })
                    },
                    bindings,
                )?;
                reference.plates.collect_processor_source_bindings(bindings)?;
            }
        }
        Ok(())
    }
}

struct Plate {
    current: TimelineTime,
    references: HashMap<TimelineTime, Reference>,
    identity: EffectTemporalSourceIdentity,
    maximum_samples: usize,
}

struct Reference {
    closure: Arc<Closure>,
    sources: PreviewSourcePreparation,
    media: Vec<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    titles: HashMap<BasicTitleRasterRequestIdentity, PreviewTimelineTitleRequest>,
    plates: Plan,
}

struct Planner<'a, 'scope, 'media, 'aux, 'grain, MediaFrame, TitleFrame> {
    graph: PreviewTimelineGraph<'scope>,
    settings: &'a PreviewTimelineFrameRequest<'scope>,
    freeze: &'a mut Option<&'media mut FreezeMedia<'media>>,
    media: &'a mut MediaFrame,
    title: &'a mut TitleFrame,
    auxiliary: &'a mut Option<&'aux mut PreviewAuxiliaryAssetResolver<'aux>>,
    grain: &'a mut Option<&'grain mut PreviewGrainGraphBinder<'grain>>,
    remaining: u64,
    maximum_samples: usize,
    active: Vec<Stage>,
}

// Plan memory is separate from the streamed pixel waves.
const REFERENCE_PLAN_BYTES: u64 = 16 * 1024;
const BACKING_BYTES: u64 = 32 * 1024 * 1024 * 1024;

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare<'scope, 'media, 'aux, 'grain, MediaFrame, TitleFrame>(
    closure: &Closure,
    graph: PreviewTimelineGraph<'scope>,
    settings: &PreviewTimelineFrameRequest<'scope>,
    freeze: &mut Option<&'media mut FreezeMedia<'media>>,
    media: &mut MediaFrame,
    title: &mut TitleFrame,
    auxiliary: &mut Option<&'aux mut PreviewAuxiliaryAssetResolver<'aux>>,
    grain: &mut Option<&'grain mut PreviewGrainGraphBinder<'grain>>,
) -> Result<Plan, PreviewTimelineAbort>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    if !closure.nodes().iter().any(|node| {
        node.auxiliary_visual_sources()
            .iter()
            .any(|(_, source)| matches!(source, PreparedAuxiliaryVisualSource::CleanPlate(_)))
    }) {
        return Ok(Plan::default());
    }
    let remaining = graph.scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes / 8;
    let maximum_samples = usize::try_from(remaining / REFERENCE_PLAN_BYTES).unwrap_or(usize::MAX);
    Planner {
        graph,
        settings,
        freeze,
        media,
        title,
        auxiliary,
        grain,
        remaining,
        maximum_samples,
        active: Vec::new(),
    }
    .plan(closure)
}

impl<MediaFrame, TitleFrame> Planner<'_, '_, '_, '_, '_, MediaFrame, TitleFrame>
where
    MediaFrame: FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
    TitleFrame: FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
{
    fn plan(&mut self, closure: &Closure) -> Result<Plan, PreviewTimelineAbort> {
        let mut plan = Plan::default();
        for node in closure.nodes() {
            for (key, source) in node.auxiliary_visual_sources() {
                let PreparedAuxiliaryVisualSource::CleanPlate(demand) = source else {
                    continue;
                };
                let owner = demand.placement();
                let current = demand.current_input(node.program()).map_err(error)?;
                let stage = (owner.sequence_id, owner.clip_id, current.origin());
                if self.active.contains(&stage)
                    || self.active.len()
                        == mondrian_timeline::sequence::MAX_NESTED_SEQUENCE_RENDER_DEPTH
                {
                    return Err(history_error(
                        "Clean Plate reference re-entered its active prefix",
                    ));
                }
                self.active.push(stage);
                let result = self.plate(node, demand, current);
                self.active.pop();
                plan.plates.insert((node.id(), *key), result?);
            }
        }
        Ok(plan)
    }

    fn plate(
        &mut self,
        node: &Node,
        demand: &PreparedCleanPlateDemand,
        entering: PreparedClipEffectInputSample,
    ) -> Result<Plate, PreviewTimelineAbort> {
        let current = entering.sample().placement().clip_time;
        let candidates = demand
            .reference_input_candidates(node.program(), self.maximum_samples)
            .map_err(error)?;
        let mut references = HashMap::new();
        let mut identity =
            PreviewSemanticIdentityBuilder::new(b"mondrian.preview.clean-plate-window.v1");
        node.program().visual_author_fingerprint().hash(&mut identity);
        for input in std::iter::once(Ok(entering)).chain(candidates) {
            let input = input.map_err(error)?;
            let placement = input.sample().placement();
            placement.hash(&mut identity);
            if let Entry::Vacant(entry) = references.entry(placement.clip_time) {
                let reference = self.reference(node, &input)?;
                for child in reference.closure.nodes() {
                    child.program().visual_author_fingerprint().hash(&mut identity);
                }
                for (_, key) in &reference.media {
                    key.hash(&mut identity);
                }
                let mut nested = reference
                    .plates
                    .plates
                    .values()
                    .map(|plate| plate.identity.semantic_fingerprint())
                    .collect::<Vec<_>>();
                nested.sort_unstable();
                nested.hash(&mut identity);
                entry.insert(reference);
            }
        }
        Ok(Plate {
            current,
            references,
            identity: EffectTemporalSourceIdentity::from_complete_semantic_fingerprint(
                identity.finish_identity().semantic_fingerprint(),
            ),
            maximum_samples: self.maximum_samples,
        })
    }

    fn reference(
        &mut self,
        node: &Node,
        input: &PreparedClipEffectInputSample,
    ) -> Result<Reference, PreviewTimelineAbort> {
        if self.graph.cancellation.is_canceled() {
            return Err(PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::stopped(
                    PreviewOutputStage::TimelineEvaluation,
                    "Clean Plate reference preparation was stopped",
                ),
            ));
        }
        self.charge(REFERENCE_PLAN_BYTES)?;
        let sequence = std::iter::once(self.settings.root_sequence)
            .chain(self.settings.sequences)
            .find(|seq| seq.id == node.sequence_id() && seq.revision == node.sequence_revision())
            .ok_or_else(|| {
                history_error("Clean Plate owner missing from the frozen Preview snapshot")
            })?;
        let request = PreviewTimelineFrameRequest::new(
            sequence,
            self.settings.sequences,
            node.frame(),
            node.execution_resolution(),
            self.settings.runtime_scale,
            node.color_context().clone(),
        )
        .with_raster_requirement(self.settings.raster_requirement)
        .with_title_assets(self.settings.title_assets.clone());
        let mut prepared =
            prepare_preview_timeline_sources(self.graph, &request, Some(input), self.grain)?;
        let demands = auxiliary_projection::prepare_sources(
            &mut prepared,
            self.graph,
            &request,
            self.auxiliary,
            self.grain,
        )?;
        self.charge(
            (prepared.closure.len().saturating_sub(1) as u64).saturating_mul(REFERENCE_PLAN_BYTES),
        )?;
        let PreviewPreparationState::Sources(mut sources) = prepared.state else {
            unreachable!("references are prepared before dispatch")
        };
        let mut media = Vec::new();
        let mut seen = HashSet::new();
        let mut titles = HashMap::new();
        for demand in demands {
            let (request, validated) = match demand {
                PreparedPreviewSourceDemand::Media { request, .. } => (request, None),
                PreparedPreviewSourceDemand::Auxiliary(request) => {
                    let plan = sources.auxiliary.get(&request).ok_or_else(|| {
                        history_error("Clean Plate reference lost its auxiliary source plan")
                    })?;
                    let Some(request) = plan.media_request.clone() else {
                        continue;
                    };
                    (request, Some(&plan.validated_key))
                }
                PreparedPreviewSourceDemand::BasicTitle(request) => {
                    let key = request.identity();
                    if self.freeze.is_some() {
                        titles.entry(key).or_insert(request);
                    } else if let Entry::Vacant(entry) = sources.titles.entry(key) {
                        match (self.title)(request) {
                            frame @ PreviewTimelineTitleFrame::Ready(_) => {
                                entry.insert(frame);
                            }
                            PreviewTimelineTitleFrame::Pending => {
                                return Err(PreviewTimelineAbort::Pending {
                                    dependency: PreviewTimelinePendingDependency::BasicTitle(key),
                                })
                            }
                            PreviewTimelineTitleFrame::Unavailable { reason } => {
                                return Err(PreviewTimelineAbort::Unavailable(reason))
                            }
                        }
                    }
                    continue;
                }
            };
            if !seen.insert(request.clone()) {
                continue;
            }
            if let Some(freeze) = self.freeze.as_deref_mut() {
                let mut cpu_request = request.clone();
                cpu_request.cpu_working_required = true;
                media.push((
                    request,
                    freeze(&cpu_request, validated).map_err(PreviewTimelineAbort::Unavailable)?,
                ));
            } else {
                match (self.media)(request.clone()) {
                    PreviewTimelineMediaFrame::Ready(frame)
                        if frame.presentation_quality() == FramePresentationQuality::Ready =>
                    {
                        self.charge(frame.reserved_cpu_bytes() as u64)?;
                        sources.media.insert(request, PreviewTimelineMediaFrame::Ready(frame));
                    }
                    PreviewTimelineMediaFrame::Pending { wait } => {
                        return Err(PreviewTimelineAbort::Pending {
                            dependency: PreviewTimelinePendingDependency::Media {
                                asset_id: request.asset_id,
                                wait,
                            },
                        })
                    }
                    PreviewTimelineMediaFrame::Unavailable { reason } => {
                        return Err(PreviewTimelineAbort::Unavailable(reason))
                    }
                    PreviewTimelineMediaFrame::Ready(_) => {
                        return Err(history_error(
                            "Clean Plate requires an exact Ready reference",
                        ))
                    }
                }
            }
        }
        self.charge(
            sources
                .title_bytes()
                .ok_or_else(|| history_error("Clean Plate title byte count overflowed"))?,
        )?;
        let plates = self.plan(&prepared.closure)?;
        Ok(Reference {
            closure: prepared.closure,
            sources,
            media,
            titles,
            plates,
        })
    }

    fn charge(&mut self, bytes: u64) -> Result<(), PreviewTimelineAbort> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or_else(|| history_error("Clean Plate exceeds the Preview reference-plan grant"))?;
        Ok(())
    }
}

pub(super) fn reduce_node<MediaFrame, TitleFrame>(
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
) -> Result<ResolvedPlates, PreviewTimelineAbort> {
    let mut resolved = HashMap::new();
    let node = inputs.node();
    if !node
        .auxiliary_visual_sources()
        .iter()
        .any(|(_, source)| matches!(source, PreparedAuxiliaryVisualSource::CleanPlate(_)))
    {
        return Ok(resolved);
    }
    let mut retained = inputs
        .retained_outputs()
        .try_fold(0u64, |bytes, output| {
            if let PreparedPreviewVisualOutput::Nested(frame) = output {
                bytes.checked_add(frame.reserved_cpu_bytes() as u64)
            } else {
                Some(bytes)
            }
        })
        .ok_or_else(|| history_error("Clean Plate retained frame size overflowed"))?;
    for (key, source) in node.auxiliary_visual_sources() {
        let PreparedAuxiliaryVisualSource::CleanPlate(demand) = source else {
            continue;
        };
        let plate = execution
            .plates
            .and_then(|plan| plan.plates.get(&(node.id(), *key)))
            .ok_or_else(|| history_error("Clean Plate has no admitted reference plan"))?;
        let scratch = execution.scratch;
        let limit = scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes;
        let available = limit
            .checked_sub(retained)
            .ok_or_else(|| history_error("Clean Plate exceeds the Preview working-set grant"))?;
        let mut render = |reference: &Reference, control: &mut EffectProcessorControl<'_>| {
            reference.render(
                scratch,
                execution.fetch_references,
                execution.reference_titles,
                execution.processor_inputs.as_deref_mut(),
                execution.blocked,
                control,
            )
        };
        let current = plate.references.get(&plate.current).expect("entering reference planned");
        let entering_frame =
            with_cpu_limit(scratch, available, || render(current, execution.control))?;
        let mut identity =
            PreviewSemanticIdentityBuilder::new(b"mondrian.preview.clean-plate-output.v2");
        plate.identity.hash(&mut identity);
        node.time().hash(&mut identity);
        key.hash(&mut identity);
        let mut reusable = true;
        let mut take_working = |frame: MediaPreviewFrame| {
            let fingerprint = frame.render_cache_source_fingerprint();
            reusable &= frame.permits_cross_call_reuse() && fingerprint.is_some();
            fingerprint
                .unwrap_or_else(|| frame.identity().semantic_fingerprint())
                .hash(&mut identity);
            let mut prepared = frame
                .working_frame_with_session(scratch.borrow_mut().color_execution_mut())
                .map_err(error)?;
            Ok::<_, PreviewTimelineAbort>(prepared.frame)
        };
        let entering = take_working(entering_frame)?;
        let raster = entering.rgba_f32();
        let grid = CleanPlateGrid {
            extent: EffectFrameExtent::new(raster.width, raster.height),
            sampling: raster.sampling,
            working_color_space: raster.color_space,
        };
        let pixel_bytes = (u64::from(raster.width) * u64::from(raster.height))
            .checked_mul(16)
            .ok_or_else(|| history_error("Clean Plate raster size overflowed"))?;
        drop(entering);
        let largest_reference =
            plate.references.values().try_fold(0u64, |largest, reference| {
                let materialization = reference
                    .closure
                    .conservative_cpu_materialization_active_bytes()
                    .map_err(error)?;
                reference
                    .estimated_active_bytes(materialization)
                    .map(|bytes| largest.max(bytes))
            })?;
        let capture_bytes = available
            .saturating_sub(largest_reference.saturating_sub(pixel_bytes))
            .min(pixel_bytes.saturating_mul(2).saturating_add(64 * 1024 * 1024));
        let reference_limit = available.saturating_sub(capture_bytes.saturating_sub(pixel_bytes));
        let output = demand
            .reduce(
                node.program(),
                CleanPlateReductionRequest {
                    grid,
                    source_identity: plate.identity,
                    tracking_settings: Default::default(),
                    maximum_tracking_samples: plate.maximum_samples,
                    track: None,
                    grant: CleanPlateCaptureGrant {
                        active_bytes: usize::try_from(capture_bytes).unwrap_or(usize::MAX),
                        backing_bytes: BACKING_BYTES,
                        band_input_bytes: usize::MAX,
                        band_pixels: usize::MAX,
                    },
                    backend: CleanPlateReductionBackend::Cpu,
                },
                |_| tempfile::tempfile(),
                |input, control| {
                    let reference =
                        plate.references.get(&input.sample().placement().clip_time).ok_or_else(
                            || "reference is outside the frozen Preview window".to_owned(),
                        )?;
                    with_cpu_limit(scratch, reference_limit, || {
                        take_working(render(reference, control)?)
                    })
                    .map_err(|error| format!("{error:?}"))
                },
                execution.control,
            )
            .map_err(error)?;
        retained = retained
            .checked_add(pixel_bytes)
            .ok_or_else(|| history_error("Clean Plate retained frame size overflowed"))?;
        grid.extent.hash(&mut identity);
        grid.sampling.hash(&mut identity);
        grid.working_color_space.hash(&mut identity);
        let identity = identity.finish_identity();
        resolved.insert(
            *key,
            MediaPreviewFrame::from_working(
                output,
                Resolution {
                    width: grid.extent.width(),
                    height: grid.extent.height(),
                },
                identity,
                FramePresentationQuality::Ready,
                PreviewDecodeExecutionSummary::default(),
            )
            .with_render_cache_source_fingerprint(reusable.then(|| identity.semantic_fingerprint()))
            .with_cross_call_reuse(reusable),
        );
    }
    Ok(resolved)
}

impl Reference {
    fn estimated_active_bytes(&self, materialization: u64) -> Result<u64, PreviewTimelineAbort> {
        self.titles.values().try_fold(materialization, |active, request| {
            let resolution = request.target_resolution;
            u64::from(resolution.width)
                .checked_mul(u64::from(resolution.height))
                .and_then(|pixels| pixels.checked_mul(16))
                .and_then(|bytes| active.checked_add(bytes))
                .ok_or_else(|| history_error("Clean Plate title byte count overflowed"))
        })
    }

    fn render(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
        fetch: Option<&dyn ReferenceMedia>,
        title_rasterizer: &RefCell<mondrian_renderer::BasicTitleRasterizer>,
        processor_inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<MediaPreviewFrame, PreviewTimelineAbort> {
        let mut sources = self.sources.clone();
        if !self.media.is_empty() {
            let keys = self.media.iter().map(|(_, key)| key.clone()).collect::<Vec<_>>();
            let frames = fetch
                .ok_or_else(|| {
                    history_error("Clean Plate reference media dispatcher is unavailable")
                })?
                .fetch(&keys, control)
                .map_err(error)?;
            if frames.len() != keys.len() {
                return Err(history_error("Clean Plate reference reply was incomplete"));
            }
            for ((request, key), frame) in self.media.iter().zip(frames) {
                if frame.source_key() != Some(key) {
                    return Err(history_error(
                        "Clean Plate reference reply changed its frozen media key",
                    ));
                }
                sources.media.insert(request.clone(), PreviewTimelineMediaFrame::Ready(frame));
            }
        }
        let mut closure = Arc::clone(&self.closure);
        Arc::make_mut(&mut closure)
            .bind_temporal_media_image_domains(|node, batch| {
                preview_temporal_media_image_domain(node, batch, &sources)
            })
            .map_err(error)?;
        let materialization =
            closure.conservative_cpu_materialization_active_bytes().map_err(error)?;
        let grant = scratch.borrow().cpu_working_set_diagnostics().grant;
        let admit = |required| {
            scratch
                .borrow()
                .admit_cpu_active_working_set(required, TimelineCpuCompositePrecision::Float32)
                .map_err(error)
        };
        admit(self.estimated_active_bytes(materialization)?)?;
        let mut title_bytes = 0u64;
        for (key, request) in &self.titles {
            control.check().map_err(error)?;
            let frame = title_rasterizer
                .borrow_mut()
                .rasterize(
                    &request.title,
                    request.author_resolution,
                    request.title_safe_margin,
                    request.target_resolution,
                    request.working_color_space,
                    request.sample_aspect_ratio,
                )
                .map_err(error)?;
            title_bytes = title_bytes
                .checked_add(frame.retained_bytes() as u64)
                .ok_or_else(|| history_error("Clean Plate title byte count overflowed"))?;
            // Decoration can extend beyond the estimated canvas.
            admit(
                materialization
                    .checked_add(title_bytes)
                    .ok_or_else(|| history_error("Clean Plate title byte count overflowed"))?,
            )?;
            sources.titles.insert(*key, PreviewTimelineTitleFrame::Ready(frame));
        }
        let mut media = |request| {
            sources.media.get(&request).cloned().unwrap_or_else(|| {
                PreviewTimelineMediaFrame::Unavailable {
                    reason: PreviewUnavailability::blocked(
                        PreviewOutputStage::MediaResolution,
                        "Clean Plate media was not admitted",
                    ),
                }
            })
        };
        let mut title = |request: PreviewTimelineTitleRequest| {
            sources.titles.get(&request.identity()).cloned().unwrap_or_else(|| {
                PreviewTimelineTitleFrame::Unavailable {
                    reason: PreviewUnavailability::blocked(
                        PreviewOutputStage::GeneratedSource,
                        "Clean Plate title was not admitted",
                    ),
                }
            })
        };
        let mut adapter = PreviewTimelineExecutionAdapter {
            closure: &closure,
            sources: &sources,
            media_frame: &mut media,
            title_frame: &mut title,
            scratch,
            facts: Vec::new(),
            control,
            processor_client: None,
            processor_inputs,
            blocked,
            temporal_gpu_input_lease: None,
            plates: Some(&self.plates),
            fetch_references: fetch,
            reference_titles: title_rasterizer,
        };
        let mut execute = || {
            execute_prepared_visual_closure(&closure, &mut adapter)
                .map_err(|error| history_error(format!("{error:?}")))
        };
        let output = if title_bytes == 0 {
            execute()?
        } else {
            let active = grant.max_active_bytes.checked_sub(title_bytes).ok_or_else(|| {
                history_error("Clean Plate titles exceed the Preview working-set grant")
            })?;
            with_cpu_limit(scratch, active, execute)?
        };
        match output {
            PreparedPreviewVisualOutput::Nested(frame) => {
                // The evaluated frame carries the actual face digest. Historical
                // font bytes are not checked by the cache-hit path.
                let reusable = frame.permits_cross_call_reuse() && self.titles.is_empty();
                Ok(frame.with_cross_call_reuse(reusable))
            }
            PreparedPreviewVisualOutput::Root { .. } => Err(history_error(
                "Clean Plate reference returned a presentation root",
            )),
        }
    }
}

fn with_cpu_limit<T>(
    scratch: &RefCell<TimelineCompositeScratch>,
    max_active_bytes: u64,
    run: impl FnOnce() -> Result<T, PreviewTimelineAbort>,
) -> Result<T, PreviewTimelineAbort> {
    let previous = scratch.borrow().cpu_working_set_diagnostics().grant;
    scratch.borrow_mut().reconfigure_cpu_working_set(
        mondrian_renderer::TimelineCpuWorkingSetGrant { max_active_bytes, ..previous },
    );
    let result = run();
    scratch.borrow_mut().reconfigure_cpu_working_set(previous);
    result
}

fn error(error: impl std::fmt::Display) -> PreviewTimelineAbort {
    history_error(error.to_string())
}
