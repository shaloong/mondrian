//! Historical Assets use the worker's existing source transport. The current
//! auxiliary plan proves the entire immutable source configuration, so a
//! historical request can change only the exact decode target.
use super::*;
use crate::app::preview_auxiliary::{auxiliary_asset_time, PreviewAuxiliaryWorkReservation};
use mondrian_core::{SourceSampleTarget, TimelineTime};
use mondrian_effects::{simulation_history::SimulationRevision, EffectProcessorControl};
use mondrian_renderer::{
    asset_simulation_revision, register_timeline_auxiliary_raster, timeline_auxiliary_frame_view,
    SimulationPictureHost,
};

type Node = PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>;

pub(in crate::app::preview_timeline_execution) struct SimulationScope<'a> {
    pub(in crate::app::preview_timeline_execution) viewer_budget:
        Option<EffectGraphExecutionBudget>,
    pub(in crate::app::preview_timeline_execution) projection_bytes: u64,
    pub(in crate::app::preview_timeline_execution) range: Option<RangeSession<'a>>,
    pub(in crate::app::preview_timeline_execution) blocked:
        &'a mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
}

pub(in crate::app::preview_timeline_execution) fn bind_simulations(
    closure: &PreviewClosure,
    sources: &PreviewSourcePreparation,
    scratch: &RefCell<TimelineCompositeScratch>,
    control: &mut EffectProcessorControl<'_>,
    client: Option<&mut PreviewProcessorSourceClient<'_>>,
    scope: SimulationScope<'_>,
) -> Result<Option<(PreviewClosure, u64)>, PreviewUnavailability> {
    let SimulationScope { viewer_budget, projection_bytes, range, blocked } = scope;
    if !closure.nodes().iter().any(Node::needs_simulation_history) {
        return Ok(None);
    }
    let client = client
        .ok_or_else(|| unavailable("simulation requires the Visual worker source transport"))?;
    let grant = scratch.borrow().cpu_working_set_diagnostics().grant;
    let titles = sources
        .title_bytes()
        .ok_or_else(|| unavailable("simulation title size overflow"))?;
    let available = grant
        .max_active_bytes
        .checked_sub(titles)
        .and_then(|v| v.checked_sub(projection_bytes))
        .ok_or_else(|| unavailable("simulation exhausted the Preview working set"))?;
    let Some((bound, held)) = closure.bind_simulations(
        available,
        &mut Pictures {
            sources,
            scratch,
            control,
            client,
            range,
            blocked,
            calibration: None,
            views: Default::default(),
            last: None,
            reservation: None,
        },
    )?
    else {
        return Ok(None);
    };
    let active = bound
        .conservative_cpu_nested_materialization_active_bytes()
        .map_err(|e| unavailable(e.to_string()))?;
    let inputs =
        auxiliary_budget::estimate_prepared_auxiliary_working_set(&bound, sources)?.working_bytes;
    if active
        .checked_add(inputs as u64)
        .and_then(|v| v.checked_add(held))
        .is_none_or(|v| v > available)
    {
        return Err(unavailable(
            "simulation and Preview materialization exceed the active grant",
        ));
    }
    // The execution ledger owns semantic fingerprints. Re-run normal route
    // admission for the new immutable graphs, never patch fingerprints.
    let bound = bound
        .try_map_payload(|node, current| {
            let original = closure.node(node.id()).expect("simulation preserves node IDs");
            if !original.needs_simulation_history() {
                return Ok(original.evaluation().payload().clone());
            }
            match viewer_budget {
                Some(budget) => prepare_preview_routes(
                    node,
                    current,
                    budget,
                    &mut scratch.borrow_mut(),
                    original.evaluation().payload().uses_interactive_approximation(),
                ),
                None => PreparedTimelinePreviewEffectRoutes::prepare_ordered(
                    node,
                    &scratch.borrow(),
                    None,
                ),
            }
        })
        .map_err(|e| unavailable(e.to_string()))?;
    Ok(Some((bound, held)))
}

struct Pictures<'a, 'work, 'ctrl> {
    sources: &'a PreviewSourcePreparation,
    range: Option<RangeSession<'a>>,
    blocked: &'a mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    calibration: Option<RefCell<PreviewGrainCalibrationCache>>,
    views: auxiliary_projection::OrderedProgramViews,
    scratch: &'a RefCell<TimelineCompositeScratch>,
    client: &'a mut PreviewProcessorSourceClient<'work>,
    control: &'a mut EffectProcessorControl<'ctrl>,
    last: Option<Picture>,
    reservation: Option<(usize, PreviewAuxiliaryWorkReservation)>,
}

struct Picture {
    reference: VisualSourceReference,
    sample: Option<SourceSampleTarget>,
    working: CpuColorFrame,
    // Keep the original store lease until the last borrowed sample returns.
    _source: Option<MediaPreviewFrame>,
}

fn prepared_asset<'a>(
    sources: &'a PreviewSourcePreparation,
    owner: &Node,
    reference: VisualSourceReference,
    admission_time: TimelineTime,
) -> Result<&'a PreviewAuxiliaryAssetPlan, PreviewUnavailability> {
    let request = PreviewAuxiliaryAssetRequest {
        reference,
        sequence_time: admission_time,
        target_resolution: owner.execution_resolution(),
        input_color: owner.color_context().media_input(false),
    };
    let plan = sources
        .auxiliary
        .get(&request)
        .filter(|_| !sources.unavailable_auxiliary.contains(&request))
        .ok_or_else(|| unavailable("simulation Asset was not admitted for this consumer"))?;
    if !plan.validated_key.decode.source().fingerprint().authorizes_reuse() {
        return Err(unavailable("simulation Asset lost its revision proof"));
    }
    Ok(plan)
}

fn requested_key(
    plan: &PreviewAuxiliaryAssetPlan,
    sample: SourceSampleTarget,
) -> Result<MediaPreviewKey, PreviewUnavailability> {
    let mut key = plan.validated_key.clone();
    key.decode = key.decode.at_source_sample(sample).map_err(|e| unavailable(e.to_string()))?;
    Ok(key)
}

impl SimulationPictureHost<PreparedTimelinePreviewEffectRoutes> for Pictures<'_, '_, '_> {
    type Error = PreviewUnavailability;
    fn invalid(message: String) -> Self::Error {
        unavailable(message)
    }
    fn check(&mut self) -> Result<(), Self::Error> {
        self.control.check().map_err(|_| {
            PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineComposite,
                "Preview simulation canceled",
            )
        })
    }

    fn revision(
        &mut self,
        owner: &Node,
        reference: VisualSourceReference,
        admission_time: TimelineTime,
    ) -> Result<Option<SimulationRevision>, Self::Error> {
        let plan = prepared_asset(self.sources, owner, reference, admission_time)?;
        let key = requested_key(plan, SourceSampleTarget::covering(TimelineTime::ZERO))?;
        let source = key.decode.source();
        if mondrian_media::MediaFileFingerprint::capture(source.path()) != source.fingerprint() {
            return Err(unavailable(
                "simulation Asset revision changed before replay",
            ));
        }
        Ok(Some(asset_simulation_revision((
            "preview",
            key,
            plan.extent,
        ))))
    }

    fn load(
        &mut self,
        owner: &Node,
        reference: VisualSourceReference,
        admission_time: TimelineTime,
        sequence_time: TimelineTime,
        available_bytes: usize,
    ) -> Result<&CpuColorFrame, Self::Error> {
        let VisualSourceReference::Asset { retime, .. } = reference else {
            return Err(unavailable("simulation lost its Asset reference"));
        };
        let plan = prepared_asset(self.sources, owner, reference, admission_time)?;
        let sample = auxiliary_asset_time(plan.extent, retime, sequence_time)
            .map_err(unavailable)?
            .source_sample;
        if !self
            .last
            .as_ref()
            .is_some_and(|picture| picture.sample == sample && picture.reference == reference)
        {
            self.last = None;
            let resolution = plan.validated_key.residency_resolution();
            let required = u64::from(resolution.width)
                .checked_mul(u64::from(resolution.height))
                .and_then(|p| p.checked_mul(if sample.is_some() { 48 } else { 16 }));
            let required = required
                .and_then(|bytes| usize::try_from(bytes).ok())
                .filter(|&bytes| bytes <= available_bytes)
                .ok_or_else(|| unavailable("historical Asset exceeds the Preview grant"))?;
            let deadline = owner.evaluation().execution_request().cancellation().deadline();
            if self.reservation.as_ref().is_none_or(|(bytes, _)| *bytes < required) {
                self.reservation = None;
                let lease = self
                    .client
                    .reserve_auxiliary(required, None, deadline, self.control)
                    .map_err(|e| unavailable(e.to_string()))?;
                validate_auxiliary_working_reservation(required, lease.as_ref())
                    .map_err(|e| e.unavailability())?;
                self.reservation = lease.map(|lease| (required, lease));
            }
            let extent = EffectFrameExtent::new(resolution.width, resolution.height);
            let sampling = plan
                .validated_key
                .picture_geometry
                .image_sampling(resolution)
                .map_err(|e| unavailable(e.to_string()))?;
            let media = if let Some(target) = sample {
                let key = requested_key(plan, target)?;
                let reply = self
                    .client
                    .fetch_reference_frames(std::slice::from_ref(&key), deadline, self.control)
                    .map_err(|e| unavailable(e.to_string()))?;
                let [frame]: [_; 1] = reply
                    .try_into()
                    .map_err(|_| unavailable("simulation received an incomplete media reply"))?;
                if frame.source_key() != Some(&key)
                    || frame.presentation_quality() != FramePresentationQuality::Ready
                    || frame.cpu_image_domain() != Some((extent, sampling))
                {
                    return Err(unavailable(
                        "simulation requires an exact Ready source on the admitted image grid",
                    ));
                }
                Some(frame)
            } else {
                None
            };
            let source = media
                .as_ref()
                .map(|frame| {
                    frame
                        .working_frame_with_session(self.scratch.borrow_mut().color_execution_mut())
                        .map(|value| value.frame)
                        .map_err(|e| unavailable(e.to_string()))
                })
                .transpose()?;
            if let Some(value) = &source {
                let view = timeline_auxiliary_frame_view(value);
                if (view.extent(), view.sampling()) != (extent, sampling) {
                    return Err(unavailable("simulation working frame changed its domain"));
                }
            }
            let working = register_timeline_auxiliary_raster(
                source.as_ref(),
                extent,
                sampling,
                owner.color_context().working_color_space(),
                self.control,
            )
            .map_err(|e| unavailable(e.to_string()))?;
            self.last = Some(Picture { reference, sample, working, _source: media });
        }
        Ok(&self.last.as_ref().expect("validated simulation media").working)
    }

    fn load_visual(
        &mut self,
        input: mondrian_renderer::SimulationVisualInput<'_, PreparedTimelinePreviewEffectRoutes>,
    ) -> Result<&CpuColorFrame, Self::Error> {
        self.check()?;
        self.last = None;
        let range =
            self.range.ok_or_else(|| unavailable("simulation has no pinned visual range"))?;
        let sources = range
            .sources
            .ok_or_else(|| unavailable("simulation has no frozen source transport"))?;
        let scratch = self.scratch;
        let limit = input.available_bytes() as u64;
        if limit > scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes {
            return Err(unavailable("simulation exceeded its Preview grant"));
        }
        let deadline = input.owner().evaluation().execution_request().cancellation().deadline();
        let working = clean_plate::with_cpu_limit(scratch, limit, || {
            let mut transport = OrderedTransport {
                client: &mut *self.client,
                control: &mut *self.control,
                calibration: self
                    .calibration
                    .take()
                    .unwrap_or_else(|| RefCell::new(sources.calibration.clone())),
                views: std::mem::take(&mut self.views),
            };
            let picture = range
                .owner
                .prepare_sample(
                    input.owner(),
                    SampleTarget::Simulation(&input),
                    Some(sources),
                    scratch,
                    Some(&mut transport),
                )
                .map_err(frozen_failure)?;
            let (frame, grid, sampling) = match picture {
                SamplePicture::Frame(frame) => {
                    let root = frame
                        .closure
                        .node(frame.closure.root())
                        .ok_or_else(|| unavailable("missing simulation root"))?;
                    let grid = root.execution_resolution();
                    let sampling = root
                        .materialization_contract()
                        .image_sampling(grid)
                        .map_err(|e| unavailable(e.to_string()))?;
                    let engine = root.color_context().engine().clone();
                    (Some((frame, engine)), grid, sampling)
                }
                SamplePicture::Transparent(grid, sampling) => (None, grid, sampling),
            };
            let required = input.working_bytes(grid, frame.is_some()).map_err(unavailable)?;
            if self.reservation.as_ref().is_none_or(|(bytes, _)| *bytes != required) {
                self.reservation = None;
                let lease = transport
                    .client
                    .reserve_auxiliary(required, None, deadline, transport.control)
                    .map_err(|e| unavailable(e.to_string()))?;
                validate_auxiliary_working_reservation(required, lease.as_ref())
                    .map_err(|e| e.unavailability())?;
                self.reservation = lease.map(|lease| (required, lease));
            }
            let output = if let Some((frame, engine)) = frame {
                let mut output = None;
                range.owner.render_frame(
                    frame.admit(scratch, None)?,
                    FramePurpose::History { sampling, output: &mut output },
                    range,
                    scratch,
                    &mut transport,
                    self.blocked,
                )?;
                let frame = output
                    .ok_or_else(|| unavailable("simulation did not return a working frame"))?;
                Some((frame, engine))
            } else {
                None
            };
            self.calibration = Some(transport.calibration);
            self.views = transport.views;
            input
                .register(
                    output,
                    grid,
                    sampling,
                    scratch.borrow_mut().color_execution_mut(),
                    transport.control,
                )
                .map_err(unavailable)
        })?;
        self.check()?;
        self.last = Some(Picture {
            reference: input.reference(),
            sample: None,
            working,
            _source: None,
        });
        Ok(&self.last.as_ref().expect("rendered simulation picture").working)
    }

    fn release(&mut self) {
        self.last = None;
        self.reservation = None;
    }
}
