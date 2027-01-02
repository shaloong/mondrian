//! Prepare frozen reference addresses and resolve one reference root at a time.

use mondrian_core::TimelineTime;
use mondrian_effects::EffectProcessorControl;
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

#[derive(Default)]
pub(super) struct Plan {
    pub(super) sparse: Option<ordered::SparseRange>,
    sparse_evidence: std::sync::Mutex<StageEvidence>,
    plates: HashMap<(PreparedVisualFrameNodeId, PreparedVisualAuxiliaryKey), Plate>,
}

/// Track each distinct media configuration once. Every individual reply
/// still proves its own timestamp before the worker drops the picture.
#[derive(Default)]
struct StageEvidence {
    configurations: HashMap<PreviewTimelineMediaRequest, usize>,
    evidence: CleanPlateSourceEvidence,
}

/// Frozen inputs required to validate a computed window before a cache hit or
/// publication. It owns source facts even after each reference raster retires.
#[derive(Default)]
pub(crate) struct CleanPlateSourceEvidence {
    pub(crate) ordered: bool,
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
            && self.sparse_evidence.lock().is_ok_and(|e| e.evidence.sequences.is_empty())
    }

    pub(super) fn evidence(&self) -> Option<Arc<CleanPlateSourceEvidence>> {
        self.evidence_with_policy(false)
    }

    pub(super) fn evidence_with_policy(
        &self,
        ordered: bool,
    ) -> Option<Arc<CleanPlateSourceEvidence>> {
        if self.is_empty() {
            return None;
        }
        let mut evidence = CleanPlateSourceEvidence { ordered, ..Default::default() };
        self.collect_evidence(&mut evidence, &mut HashSet::new());
        Some(Arc::new(evidence))
    }

    fn collect_evidence(
        &self,
        evidence: &mut CleanPlateSourceEvidence,
        seen_media: &mut HashSet<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    ) {
        let state = self.sparse_evidence.lock().unwrap_or_else(|poison| poison.into_inner());
        let dynamic = &state.evidence;
        evidence.sequences.extend(dynamic.sequences.iter().copied());
        evidence.media.extend(
            dynamic.media.iter().filter(|pair| seen_media.insert((*pair).clone())).cloned(),
        );
        evidence.auxiliary.extend(dynamic.auxiliary.clone());
        evidence
            .unavailable_auxiliary
            .extend(dynamic.unavailable_auxiliary.iter().cloned());
        drop(state);
        for plate in self.plates.values() {
            for reference in plate.references.values() {
                reference.collect_evidence(evidence, seen_media);
            }
        }
    }
}

struct Plate {
    current: TimelineTime,
    references: HashMap<TimelineTime, Reference>,
    identity: EffectTemporalSourceIdentity,
    maximum_samples: usize,
}

pub(super) struct Reference {
    projection: Option<Arc<auxiliary_projection::PreviewAuxiliaryProjectionContext>>,
    closure: Arc<Closure>,
    sources: PreviewSourcePreparation,
    media: Vec<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    titles: HashMap<BasicTitleRasterRequestIdentity, PreviewTimelineTitleRequest>,
    plates: Plan,
}

pub(super) struct ReferenceSources {
    pub(super) projection: Option<Arc<auxiliary_projection::PreviewAuxiliaryProjectionContext>>,
    pub(super) closure: Arc<Closure>,
    pub(super) sources: PreviewSourcePreparation,
    pub(super) demands: Vec<PreparedPreviewSourceDemand>,
}

type PrepareReference<'a> = dyn FnMut(&Node, &PreparedClipEffectInputSample) -> Result<ReferenceSources, PreviewTimelineAbort>
    + 'a;

pub(super) enum Capture<'a> {
    Frozen(&'a mut FreezeMedia<'a>),
    Inline {
        media: &'a mut dyn FnMut(PreviewTimelineMediaRequest) -> PreviewTimelineMediaFrame,
        title: &'a mut dyn FnMut(PreviewTimelineTitleRequest) -> PreviewTimelineTitleFrame,
    },
}

struct Planner<'a> {
    prepare: &'a mut PrepareReference<'a>,
    capture: Capture<'a>,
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
    let capture = match freeze.as_deref_mut() {
        Some(freeze) => Capture::Frozen(freeze),
        None => Capture::Inline { media, title },
    };
    let mut plan = prepare_with(closure, graph.scratch, capture, &mut |node, input| {
        let sequence = std::iter::once(settings.root_sequence)
            .chain(settings.sequences)
            .find(|seq| seq.id == node.sequence_id() && seq.revision == node.sequence_revision())
            .ok_or_else(|| {
                history_error("Clean Plate owner missing from the frozen Preview snapshot")
            })?;
        let request = PreviewTimelineFrameRequest::new(
            sequence,
            settings.sequences,
            node.frame(),
            node.execution_resolution(),
            settings.runtime_scale,
            node.color_context().clone(),
        )
        .with_raster_requirement(settings.raster_requirement)
        .with_title_assets(settings.title_assets.clone());
        let mut prepared = prepare_preview_timeline_sources(graph, &request, Some(input), grain)?;
        let demands = auxiliary_projection::prepare_sources(
            &mut prepared,
            graph,
            &request,
            auxiliary,
            grain,
        )?;
        let PreviewPreparationState::Sources(sources) = prepared.state else {
            unreachable!("references are prepared before dispatch")
        };
        Ok(ReferenceSources {
            closure: prepared.closure,
            projection: prepared.projection_context,
            sources: *sources,
            demands,
        })
    })?;
    if plan.needs_range(closure) {
        plan.sparse = Some(ordered::SparseRange::capture(graph, settings)?);
    }
    Ok(plan)
}

impl Plan {
    pub(super) fn needs_simulation_worker(&self) -> bool {
        self.plates
            .values()
            .flat_map(|plate| plate.references.values())
            .any(|reference| {
                reference.closure.nodes().iter().any(Node::needs_simulation_history)
                    || reference.plates.needs_simulation_worker()
            })
    }

    fn needs_range(&self, closure: &Closure) -> bool {
        closure
            .nodes()
            .iter()
            .any(|node| ordered::has_displacement(node) || node.needs_visual_simulation_history())
            || self
                .plates
                .values()
                .flat_map(|plate| plate.references.values())
                .any(|reference| reference.plates.needs_range(&reference.closure))
    }
}

pub(super) fn prepare_with<'a>(
    closure: &Closure,
    scratch: &RefCell<TimelineCompositeScratch>,
    capture: Capture<'a>,
    prepare: &'a mut PrepareReference<'a>,
) -> Result<Plan, PreviewTimelineAbort> {
    if !closure.nodes().iter().any(|node| {
        node.auxiliary_visual_sources()
            .iter()
            .any(|(_, source)| matches!(source, PreparedAuxiliaryVisualSource::CleanPlate(_)))
    }) {
        return Ok(Plan::default());
    }
    let remaining = scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes / 8;
    let maximum_samples = usize::try_from(remaining / REFERENCE_PLAN_BYTES).unwrap_or(usize::MAX);
    Planner {
        prepare,
        capture,
        remaining,
        maximum_samples,
        active: Vec::new(),
    }
    .plan(closure)
}

/// Prepare one bounded prefix, including any nested reference windows, then
/// let the caller retire its pictures and closure before the next time group.
pub(super) fn prepare_reference<'a>(
    scratch: &RefCell<TimelineCompositeScratch>,
    freeze: &'a mut FreezeMedia<'a>,
    prepare: &'a mut PrepareReference<'a>,
    node: &Node,
    input: &PreparedClipEffectInputSample,
) -> Result<Reference, PreviewTimelineAbort> {
    let remaining = scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes / 8;
    Planner {
        prepare,
        capture: Capture::Frozen(freeze),
        remaining,
        maximum_samples: usize::try_from(remaining / REFERENCE_PLAN_BYTES).unwrap_or(usize::MAX),
        active: Vec::new(),
    }
    .reference(node, input)
}

impl Planner<'_> {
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
        if node.evaluation().execution_request().cancellation().is_canceled() {
            return Err(PreviewTimelineAbort::Unavailable(
                PreviewUnavailability::stopped(
                    PreviewOutputStage::TimelineEvaluation,
                    "Clean Plate reference preparation was stopped",
                ),
            ));
        }
        self.charge(REFERENCE_PLAN_BYTES)?;
        let ReferenceSources { closure, mut sources, demands, projection } =
            (self.prepare)(node, input)?;
        self.charge((closure.len().saturating_sub(1) as u64).saturating_mul(REFERENCE_PLAN_BYTES))?;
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
                    match &mut self.capture {
                        Capture::Frozen(_) => {
                            titles.entry(key).or_insert(request);
                            continue;
                        }
                        Capture::Inline { title, .. } => {
                            let Entry::Vacant(entry) = sources.titles.entry(key) else {
                                continue;
                            };
                            match title(request) {
                                frame @ PreviewTimelineTitleFrame::Ready(_) => {
                                    entry.insert(frame);
                                }
                                PreviewTimelineTitleFrame::Pending => {
                                    return Err(PreviewTimelineAbort::Pending {
                                        dependency: PreviewTimelinePendingDependency::BasicTitle(
                                            key,
                                        ),
                                    })
                                }
                                PreviewTimelineTitleFrame::Unavailable { reason } => {
                                    return Err(PreviewTimelineAbort::Unavailable(reason))
                                }
                            }
                        }
                    }
                    continue;
                }
            };
            if !seen.insert(request.clone()) {
                continue;
            }
            if let Capture::Frozen(freeze) = &mut self.capture {
                let mut cpu_request = request.clone();
                cpu_request.cpu_working_required = true;
                media.push((
                    request,
                    freeze(&cpu_request, validated).map_err(PreviewTimelineAbort::Unavailable)?,
                ));
            } else if let Capture::Inline { media, .. } = &mut self.capture {
                match media(request.clone()) {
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
        let plates = self.plan(&closure)?;
        Ok(Reference {
            closure,
            sources,
            media,
            titles,
            plates,
            projection,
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
    execution: &mut PreviewTimelineExecutionAdapter<'_, '_, '_, MediaFrame, TitleFrame>,
    inputs: &PreviewNodeInputs<'_>,
) -> Result<ResolvedNodeAuxiliaries, PreviewTimelineAbort> {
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
                execution.processor_client.as_deref_mut(),
                execution.reference_titles,
                execution.blocked,
                execution.range,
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
            let prepared = frame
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
    fn collect_evidence(
        &self,
        evidence: &mut CleanPlateSourceEvidence,
        seen_media: &mut HashSet<(PreviewTimelineMediaRequest, MediaPreviewKey)>,
    ) {
        evidence.sequences.extend(
            self.closure
                .nodes()
                .iter()
                .map(|node| (node.sequence_id(), node.sequence_revision())),
        );
        evidence.auxiliary.extend(self.sources.auxiliary.clone());
        evidence
            .unavailable_auxiliary
            .extend(self.sources.unavailable_auxiliary.iter().cloned());
        for (request, key) in &self.media {
            if self.sources.auxiliary.values().any(|plan| {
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
        self.plates.collect_evidence(evidence, seen_media);
    }

    pub(super) fn record_evidence(
        &self,
        plan: &Plan,
        limit: u64,
    ) -> Result<(), PreviewTimelineAbort> {
        let mut turn = CleanPlateSourceEvidence::default();
        self.collect_evidence(&mut turn, &mut HashSet::new());
        let mut state = plan
            .sparse_evidence
            .lock()
            .map_err(|_| history_error("sparse stage evidence unavailable"))?;
        let StageEvidence { configurations, evidence } = &mut *state;
        for (request, key) in turn.media {
            let mut config = request.clone();
            config.source_sample = mondrian_core::SourceSampleTarget::covering(TimelineTime::ZERO);
            match configurations.entry(config) {
                Entry::Vacant(v) => {
                    v.insert(evidence.media.len());
                    evidence.media.push((request, key));
                }
                Entry::Occupied(o) => {
                    let mut expected = evidence.media[*o.get()].1.clone();
                    expected.decode =
                        expected.decode.at_source_sample(request.source_sample).map_err(error)?;
                    if key != expected {
                        return Err(history_error(
                            "displacement stage changed its physical media source",
                        ));
                    }
                }
            }
        }
        for (request, key) in turn.auxiliary {
            if evidence.auxiliary.get(&request).is_some_and(|prior| prior != &key)
                || evidence.unavailable_auxiliary.contains(&request)
            {
                return Err(history_error(
                    "displacement stage changed an auxiliary source",
                ));
            }
            evidence.auxiliary.insert(request, key);
        }
        for request in turn.unavailable_auxiliary {
            if evidence.auxiliary.contains_key(&request) {
                return Err(history_error("displacement stage lost an auxiliary source"));
            }
            evidence.unavailable_auxiliary.insert(request);
        }
        evidence.sequences.extend(turn.sequences);
        let entries = evidence
            .sequences
            .len()
            .saturating_add(evidence.media.len())
            .saturating_add(evidence.auxiliary.len())
            .saturating_add(evidence.unavailable_auxiliary.len());
        if (entries as u64).saturating_mul(REFERENCE_PLAN_BYTES) > limit {
            return Err(history_error(
                "sparse source metadata exceeds the Preview plan grant",
            ));
        }
        Ok(())
    }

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

    pub(super) fn render(
        &self,
        scratch: &RefCell<TimelineCompositeScratch>,
        mut client: Option<
            &mut crate::app::preview_processor_sources::PreviewProcessorSourceClient<'_>,
        >,
        title_rasterizer: &RefCell<mondrian_renderer::BasicTitleRasterizer>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        range: Option<ordered::RangeSession<'_>>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<MediaPreviewFrame, PreviewTimelineAbort> {
        let mut sources = self.sources.clone();
        if !self.media.is_empty() {
            let keys = self.media.iter().map(|(_, key)| key.clone()).collect::<Vec<_>>();
            let owner = self.closure.node(self.closure.root()).expect("prepared reference root");
            let deadline = owner.evaluation().execution_request().cancellation().deadline();
            let frames = client
                .as_deref_mut()
                .ok_or_else(|| {
                    history_error("Clean Plate reference media dispatcher is unavailable")
                })?
                .fetch_reference_frames(&keys, deadline, control)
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
        // A detached stage may itself sample pictures from another layer.
        // Resolve this wave's actual domains before charging the Viewer.
        // Drop the lease at this turn's boundary, never at the end of the window.
        let projection_bytes = self.projection.as_ref().map_or(0, |context| context.bytes);
        let retained = if let Some((bound, held)) = ordered::bind_simulations(
            &closure,
            &sources,
            scratch,
            control,
            client.as_deref_mut(),
            ordered::SimulationScope {
                viewer_budget: None,
                range,
                blocked,
                projection_bytes: projection_bytes as u64,
            },
        )? {
            closure = Arc::new(bound);
            title_bytes
                .checked_add(held)
                .ok_or_else(|| history_error("stage simulation working set overflowed"))?
        } else {
            title_bytes
        };
        let working =
            auxiliary_budget::estimate_prepared_auxiliary_working_set(&closure, &sources)?
                .working_bytes;
        admit(
            materialization
                .checked_add(retained)
                .and_then(|bytes| bytes.checked_add(working as u64))
                .and_then(|bytes| bytes.checked_add(projection_bytes as u64))
                .ok_or_else(|| history_error("stage reference working set overflowed"))?,
        )?;
        let _lease = if let Some(io) = client.as_deref_mut() {
            let owner = closure.node(closure.root()).expect("prepared reference root");
            let deadline = owner.evaluation().execution_request().cancellation().deadline();
            let reservation = io
                .reserve_auxiliary(working, self.projection.as_ref(), deadline, control)
                .map_err(error)?;
            super::super::preview_auxiliary::validate_auxiliary_working_reservation(
                working,
                reservation.as_ref(),
            )
            .map_err(|error| error.unavailability())?;
            reservation
        } else {
            None
        };
        if let Some(context) = &self.projection {
            context.validate().map_err(|error| error.unavailability())?;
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
            processor_client: client,
            blocked,
            temporal_gpu_input_lease: None,
            plates: Some(&self.plates),
            range,
            reference_titles: title_rasterizer,
        };
        let mut execute = || {
            execute_prepared_visual_closure(&closure, &mut adapter)
                .map_err(|error| history_error(format!("{error:?}")))
        };
        let output = if retained == 0 {
            execute()?
        } else {
            let active = grant.max_active_bytes.checked_sub(retained).ok_or_else(|| {
                history_error("retained stage inputs exceed the Preview working-set grant")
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

pub(super) fn with_cpu_limit<T>(
    scratch: &RefCell<TimelineCompositeScratch>,
    max_active_bytes: u64,
    run: impl FnOnce() -> T,
) -> T {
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
