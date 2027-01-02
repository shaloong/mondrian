//! A settled Preview attempt uses the shared ordered frame contract and the
//! existing Visual worker. It owns one selected working raster.

use super::*;
use crate::app::preview_access_mode::MediaPreviewKey;
use crate::app::preview_auxiliary::{
    resolve_preview_auxiliary_asset, validate_auxiliary_working_reservation,
    PreviewAuxiliaryAssetError,
};
use crate::app::preview_frame_store::PreviewOwnedWorkingFrame;
use crate::app::preview_hardware_admission::PreviewHardwareDecodeAdmissionState;
use crate::app::preview_processor_sources::{
    PreviewProcessorSourceClient, PreviewProcessorSourceDefinitions,
    PreviewTimelineProcessorSources,
};
mod displacement;
mod range;
mod simulation;
use auxiliary_projection::PreviewAuxiliaryProjectionContext;
pub(super) use displacement::{has_displacement, materialize_displacements};
use mondrian_assets::AssetRecord;
use mondrian_effects::{EffectSequentialRender, EffectSequentialRenderPreflight};
use mondrian_playback::ViewerFrameWorkLease;
use mondrian_renderer::{PreparedVisualNestedRange, PreparedVisualRangeClosure};
pub(super) use range::{RangeSession, SparseRange};
pub(super) use simulation::{bind_simulations, SimulationScope};
use std::ops::RangeInclusive;
use std::sync::Mutex;

use crate::app::preview_media_source::PreviewMediaSourceOutcome;
use crate::app::preview_runtime::grain_calibration::{
    PreviewGrainBindingUse, PreviewGrainCalibrationCache, PreviewGrainSource,
};

/// Frozen physical keys and the result reservation of this exact attempt.
/// Only the Visual worker takes the reservation, once it enters execution.
pub(in crate::app) struct OrderedPreviewSources {
    assets: HashMap<AssetId, AssetRecord>,
    sparse_proxy_assets: HashSet<AssetId>,
    hardware: PreviewHardwareDecodeAdmissionState,
    config: mondrian_media::ProxyConfig,
    quality: mondrian_media::PreviewRepresentationQuality,
    calibration: PreviewGrainCalibrationCache,
    result: Mutex<Option<ViewerFrameWorkLease>>,
}

impl std::fmt::Debug for OrderedPreviewSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderedPreviewSources").finish_non_exhaustive()
    }
}

impl OrderedPreviewSources {
    pub(in crate::app) fn new(
        assets: HashMap<AssetId, AssetRecord>,
        hardware: PreviewHardwareDecodeAdmissionState,
        config: mondrian_media::ProxyConfig,
        quality: mondrian_media::PreviewRepresentationQuality,
        calibration: PreviewGrainCalibrationCache,
        result: impl Into<Option<ViewerFrameWorkLease>>,
    ) -> Self {
        Self {
            assets,
            sparse_proxy_assets: HashSet::new(),
            hardware,
            config,
            quality,
            calibration,
            result: Mutex::new(result.into()),
        }
    }

    /// Discontinuous sampling inherits the visible frame's authorized proxy
    /// choices. A sequential traversal still requests originals throughout.
    pub(in crate::app) fn with_sparse_proxies(mut self, allow: impl Fn(AssetId) -> bool) -> Self {
        self.sparse_proxy_assets = self.assets.keys().copied().filter(|id| allow(*id)).collect();
        self
    }

    fn media_key(
        &self,
        request: &PreviewTimelineMediaRequest,
    ) -> Result<MediaPreviewKey, PreviewUnavailability> {
        let asset = self.assets.get(&request.asset_id).ok_or_else(|| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                format!(
                    "asset {} is missing from the ordered Preview snapshot",
                    request.asset_id
                ),
            )
        })?;
        let resolved = request.resolve_source(
            asset,
            &self.config,
            self.hardware,
            self.quality,
            if self.sparse_proxy_assets.contains(&request.asset_id) {
                TimelineMediaAccess::Viewer {
                    prefer_proxy: true,
                    request_missing_proxy_generation: false,
                    force_cpu: true,
                }
            } else {
                TimelineMediaAccess::Ordered
            },
        )?;
        let blocked =
            |detail| PreviewUnavailability::blocked(PreviewOutputStage::MediaResolution, detail);
        match resolved {
            PreviewMediaSourceOutcome::Ready(source) => Ok(source.key),
            PreviewMediaSourceOutcome::ColorRejected(source) => Err(blocked(format!(
                "asset {} input color interpretation was rejected: {}",
                source.asset_id,
                source.diagnostic.summary(),
            ))),
            PreviewMediaSourceOutcome::Unavailable(source) => Err(blocked(format!(
                "asset {} source is unavailable: {}",
                source.asset_id, source.reason,
            ))),
        }
    }

    fn auxiliary_plan(
        &self,
        request: &PreviewAuxiliaryAssetRequest,
    ) -> Result<PreviewAuxiliaryAssetPlan, PreviewAuxiliaryAssetError> {
        let VisualSourceReference::Asset { asset_id, .. } = request.reference else {
            return Err(unavailable("ordered Preview received a non-Asset picture request").into());
        };
        let asset = self.assets.get(&asset_id).ok_or_else(|| {
            PreviewAuxiliaryAssetError::SourceUnavailable(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                format!("auxiliary Asset {asset_id} is missing from the ordered Preview snapshot"),
            ))
        })?;
        resolve_preview_auxiliary_asset(request, asset, self.hardware)
    }
}

/// One transport per attempt. Preflight and traversal share a bounded
/// observation cache, never an author's mutable runtime or a decoded raster.
struct OrderedTransport<'a, 'work, 'ctrl> {
    client: &'a mut PreviewProcessorSourceClient<'work>,
    control: &'a mut mondrian_effects::EffectProcessorControl<'ctrl>,
    calibration: RefCell<PreviewGrainCalibrationCache>,
    views: auxiliary_projection::OrderedProgramViews,
}

impl OrderedTransport<'_, '_, '_> {
    fn bind_grain(
        &mut self,
        inputs: &OrderedPreviewSources,
        cancellation: &ExecutionCancellationToken,
        binding: PreviewGrainGraphBinding<'_>,
        graph: Arc<CompiledEffectGraph>,
    ) -> Result<Arc<CompiledEffectGraph>, PreviewTimelineAbort> {
        let id = binding.media.asset_id;
        let asset = inputs.assets.get(&id).ok_or_else(|| {
            unavailable(format!(
                "grain Asset {id} is missing from the ordered Preview snapshot"
            ))
        })?;
        PreviewGrainSource {
            asset,
            cache: &self.calibration,
            proxy_config: &inputs.config,
            hardware: inputs.hardware,
        }
        .bind(
            binding,
            graph,
            PreviewGrainBindingUse::Materialize(cancellation),
            |key| match self.client.fetch_reference_frames(
                std::slice::from_ref(key),
                cancellation.deadline(),
                self.control,
            ) {
                Ok(mut frames) if frames.len() == 1 => {
                    PreviewTimelineMediaFrame::Ready(frames.remove(0))
                }
                Ok(_) => PreviewTimelineMediaFrame::Unavailable {
                    reason: unavailable("ordered Preview received a different grain batch"),
                },
                Err(error) => PreviewTimelineMediaFrame::Unavailable {
                    reason: unavailable(error.to_string()),
                },
            },
            // The requested frame's calibration is already observed by Runtime.
            // Warm-up samples never publish a reusable output.
            |_, _| {},
        )
    }
}

enum FramePurpose<'a> {
    Viewer {
        sampling: mondrian_core::ImageSampling,
        facts: Option<&'a mut Vec<PreviewTimelineExecutionFact>>,
    },
    History {
        sampling: mondrian_core::ImageSampling,
        output: &'a mut Option<CpuColorFrame>,
    },
}

#[derive(Clone, Copy)]
enum SampleTarget<'a> {
    Frame(FramePosition),
    Prefix(&'a PreparedClipEffectInputSample),
    Simulation(
        &'a mondrian_renderer::SimulationVisualInput<'a, PreparedTimelinePreviewEffectRoutes>,
    ),
}

enum SamplePicture<T> {
    Frame(T),
    Transparent(Resolution, mondrian_core::ImageSampling),
}

impl<T> SamplePicture<T> {
    fn frame(self) -> Result<T, PreviewTimelineAbort> {
        match self {
            Self::Frame(value) => Ok(value),
            Self::Transparent(..) => Err(history_error("a prepared frame lost its source grid")),
        }
    }
}

struct OrderedFrame {
    closure: PreviewClosure,
    sources: PreviewSourcePreparation,
    projection: Option<Arc<PreviewAuxiliaryProjectionContext>>,
}

impl OrderedFrame {
    /// Admit only surviving, relevant occurrences. Unrelated stateless samples
    /// inside an occupied window must not claim the CPU route or its budget.
    fn admit(
        self,
        scratch: &RefCell<TimelineCompositeScratch>,
        mut preflight: Option<&mut EffectSequentialRenderPreflight>,
    ) -> Result<Self, PreviewUnavailability> {
        let Self { closure, sources, projection } = self;
        let scratch = scratch.borrow();
        let bytes = closure
            .conservative_cpu_materialization_active_bytes()
            .map_err(|error| unavailable(error.to_string()))?;
        scratch
            .admit_cpu_active_working_set(bytes, TimelineCpuCompositePrecision::Float32)
            .map_err(|error| unavailable(error.to_string()))?;
        let closure = closure
            .try_map_payload(|node, _| {
                PreparedTimelinePreviewEffectRoutes::prepare_ordered(
                    node,
                    &scratch,
                    preflight.as_deref_mut(),
                )
            })
            .map_err(|error| unavailable(error.to_string()))?;
        Ok(OrderedFrame { closure, sources, projection })
    }
}

struct SelectedFrame {
    frame: CpuColorFrame,
    key: PreviewOutputKey,
    projection: Option<Arc<PreviewAuxiliaryProjectionContext>>,
    evidence: Option<Arc<CleanPlateSourceEvidence>>,
}

pub(super) struct OrderedPreview {
    range: PreparedVisualRangeClosure,
    canvas: PreparedVisualChildCanvasPolicy,
    maximum_program_bytes: usize,
    graph_budget: EffectGraphExecutionBudget,
    runtime_scale: PreviewResolutionScale,
    raster_requirement: PreviewRasterRequirement,
    title_assets: Option<Arc<mondrian_core::TitleAssetMetadata>>,
}

/// Root traversal for a running Preview generation. The compositor bank
/// retains the per-occurrence cursors and native instances.
pub(in crate::app) struct OrderedPlayback {
    generation: u64,
    cancellation: mondrian_core::ExecutionCancellationToken,
    windows: Vec<RangeInclusive<i64>>,
    rendered_through: i64,
    views: auxiliary_projection::OrderedProgramViews,
}

impl OrderedPlayback {
    pub(in crate::app) fn is_retired(&self) -> bool {
        self.cancellation.is_canceled()
    }
}

struct OrderedPreviewPlan {
    windows: Vec<RangeInclusive<i64>>,
    sequence: EffectSequentialRender,
}

impl OrderedPreview {
    pub(super) fn capture(
        graph: PreviewTimelineGraph<'_>,
        request: &PreviewTimelineFrameRequest<'_>,
        last: i64,
    ) -> Result<Self, PreviewUnavailability> {
        let sequence = request.root_sequence;
        let canvas =
            preview_child_canvas_policy(request.runtime_scale, request.raster_requirement)?;
        let last = mondrian_core::TimelineTime::from_frame_position(FramePosition::new(
            last,
            sequence.time_base(),
        ))
        .map_err(|error| unavailable(error.to_string()))?;
        // A clamped standalone Clip may begin inside the final display cell,
        // after the last frame's timestamp. Freeze its source dependencies
        // through the authored end. Playback still walks only occupied frames
        // and the selected sample. Export keeps its separate, strict bounds.
        let last =
            last.max(sequence.total_duration().map_err(|error| unavailable(error.to_string()))?);
        let range = mondrian_renderer::prepare_bound_visual_range_closure(
            sequence,
            request.sequences,
            PreparedVisualNestedRange::Bounded { first: mondrian_core::TimelineTime::ZERO, last },
            |sequence| {
                if graph.cancellation.is_canceled() {
                    return Err("ordered Preview capture was canceled".to_owned());
                }
                graph.resolve_program(sequence).map_err(|error| error.detail().to_owned())
            },
        )
        .map_err(|error| unavailable(error.to_string()))?;
        Ok(Self {
            range,
            canvas,
            maximum_program_bytes: graph.programs.borrow().diagnostics().max_retained_bytes,
            graph_budget: graph.heterogeneous_graph_budget,
            runtime_scale: request.runtime_scale,
            raster_requirement: request.raster_requirement,
            title_assets: request.title_assets.clone(),
        })
    }

    pub(super) fn media_assets(&self) -> &std::collections::BTreeSet<AssetId> {
        self.range.media_asset_ids()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute(
        &self,
        work: &PreparedPreviewTimelineWork,
        sources: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: &mut PreviewProcessorSourceClient<'_>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        mut playback: Option<&mut Option<OrderedPlayback>>,
    ) -> PreviewTimelineResolution {
        if playback.is_some() {
            control.enable_completed_sequence_retirement();
        }
        let result = self.render(
            work,
            sources,
            scratch,
            control,
            client,
            blocked,
            playback.as_deref_mut(),
        );
        match result {
            Ok(resolved) => PreviewTimelineResolution::Ready(resolved),
            Err(reason) => {
                if let Some(playback) = playback {
                    playback.take();
                    let _ = scratch.borrow_mut().finish_sequential_render();
                }
                PreviewTimelineResolution::Unavailable { reason }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &self,
        work: &PreparedPreviewTimelineWork,
        sources: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: &mut PreviewProcessorSourceClient<'_>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        mut playback: Option<&mut Option<OrderedPlayback>>,
    ) -> Result<ResolvedPreviewTimeline, PreviewUnavailability> {
        let root = work.closure.node(work.closure.root()).expect("prepared closure root");
        let requested = root.position();
        let reservation = sources
            .result
            .lock()
            .map_err(|_| unavailable("ordered Preview reservation lock failed"))?
            .take()
            .ok_or_else(|| unavailable("ordered Preview attempt already entered"))?;
        let mut transport = OrderedTransport {
            client,
            control,
            calibration: RefCell::new(sources.calibration.clone()),
            views: playback
                .as_deref_mut()
                .and_then(Option::as_mut)
                .map(|active| std::mem::take(&mut active.views))
                .unwrap_or_default(),
        };
        let mut initial_plan = None;
        let (windows, rendered_through) = match playback.as_deref() {
            Some(Some(active)) => {
                if active.generation != work.request().generation() || active.is_retired() {
                    return Err(unavailable("ordered Playback lost its visual generation"));
                }
                if active.rendered_through >= requested.frame {
                    return Err(unavailable(
                        "ordered Playback requested an already executed sample",
                    ));
                }
                (&active.windows[..], Some(active.rendered_through))
            }
            _ => {
                let OrderedPreviewPlan { windows, sequence } =
                    self.preflight(work, sources, scratch, &mut transport)?;
                scratch
                    .borrow_mut()
                    .begin_sequential_render(sequence)
                    .map_err(|error| unavailable(error.to_string()))?;
                (initial_plan.insert(windows).as_slice(), None)
            }
        };
        let last_frame = *windows.last().expect("preflight includes requested frame").end();
        let stop_at = if playback.is_some() {
            requested.frame
        } else {
            last_frame
        };
        let complete = stop_at == last_frame;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut selected = None;
            let mut facts = Vec::new();
            for frame in windows.iter().flat_map(|window| {
                let first = rendered_through.map_or(*window.start(), |rendered| {
                    (*window.start()).max(rendered.saturating_add(1))
                });
                first..=(*window.end()).min(stop_at)
            }) {
                transport.control.check().map_err(|error| unavailable(error.to_string()))?;
                let Some(closure) = self.prepare(
                    FramePosition::new(frame, requested.time_base),
                    work,
                    sources,
                    scratch,
                    &mut transport,
                    None,
                )?
                else {
                    continue;
                };
                let pixels = self.render_frame(
                    closure,
                    FramePurpose::Viewer {
                        sampling: work.sampling,
                        facts: (frame == requested.frame).then_some(&mut facts),
                    },
                    RangeSession { owner: self, sources: Some(sources), active: &[] },
                    scratch,
                    &mut transport,
                    blocked,
                )?;
                if frame == requested.frame {
                    selected = pixels;
                }
            }
            let selected = selected
                .ok_or_else(|| unavailable("ordered Preview produced no requested frame"))?;
            Ok::<_, PreviewUnavailability>((selected, facts))
        }));
        let finish = if complete || !matches!(&result, Ok(Ok(_))) {
            scratch.borrow_mut().finish_sequential_render()
        } else {
            Ok(())
        };
        let (SelectedFrame { frame, key: semantic_key, projection, evidence }, facts) = match result
        {
            Ok(result) => result?,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        finish.map_err(|error| unavailable(error.to_string()))?;
        transport.control.check().map_err(|error| unavailable(error.to_string()))?;
        let actual_bytes = frame
            .rgba_f32()
            .data
            .capacity()
            .checked_mul(std::mem::size_of::<[f32; 4]>())
            .ok_or_else(|| unavailable("ordered Preview output size overflowed"))?;
        let resource = reservation
            .finish(actual_bytes)
            .map_err(|_| unavailable("ordered Preview output exceeded its reservation"))?;
        if let Some(active) = playback {
            if complete {
                active.take();
            } else if let Some(active) = active {
                active.rendered_through = requested.frame;
                active.views = transport.views;
            } else {
                *active = Some(OrderedPlayback {
                    generation: work.request().generation(),
                    cancellation: work.request().cancellation().clone(),
                    windows: initial_plan.expect("first Playback turn owns its plan"),
                    rendered_through: requested.frame,
                    views: transport.views,
                });
            }
        }
        Ok(ResolvedPreviewTimeline {
            ordered_projection: projection,
            ordered_plates: evidence,
            plan: ResolvedPreviewPlan {
                processor_sources: None,
                working: Some(PreviewOwnedWorkingFrame::new(frame, resource)),
                cpu_materialization_active_bytes: 0,
                elements: Vec::new(),
                cache_key: semantic_key,
                cache_reusable: false,
                approximation: PreviewEffectApproximation::None,
                color_context: root.color_context().clone(),
                render_cache_identity: None,
                sampling: work.sampling,
            },
            facts,
            #[cfg(test)]
            semantic_trace: work.semantic_trace.clone(),
        })
    }

    fn preflight(
        &self,
        work: &PreparedPreviewTimelineWork,
        sources: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        transport: &mut OrderedTransport<'_, '_, '_>,
    ) -> Result<OrderedPreviewPlan, PreviewUnavailability> {
        let root = work.closure.node(work.closure.root()).expect("prepared closure root");
        let requested = root.position();
        let mut windows = self
            .range
            .occupied_frame_windows(requested)
            .map_err(|error| unavailable(error.to_string()))?;
        let mut preflight = EffectSequentialRenderPreflight::default();
        let mut first_render = requested.frame;
        let mut last_render = requested.frame;
        for frame in windows.iter().cloned().flatten() {
            transport.control.check().map_err(|error| unavailable(error.to_string()))?;
            if self
                .prepare(
                    FramePosition::new(frame, requested.time_base),
                    work,
                    sources,
                    scratch,
                    transport,
                    Some(&mut preflight),
                )?
                .is_some()
            {
                first_render = first_render.min(frame);
                last_render = last_render.max(frame);
            }
        }
        let sequence = preflight.seal().map_err(|error| unavailable(error.to_string()))?;
        if sequence.is_empty() {
            return Err(unavailable(
                "ordered Preview preflight found no required occurrence",
            ));
        }
        windows.retain_mut(|window| {
            let first = (*window.start()).max(first_render);
            let last = (*window.end()).min(last_render);
            *window = first..=last;
            first <= last
        });
        Ok(OrderedPreviewPlan { windows, sequence })
    }

    fn prepare(
        &self,
        position: FramePosition,
        work: &PreparedPreviewTimelineWork,
        inputs: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        transport: &mut OrderedTransport<'_, '_, '_>,
        preflight: Option<&mut EffectSequentialRenderPreflight>,
    ) -> Result<Option<OrderedFrame>, PreviewUnavailability> {
        let root = work.closure.node(work.closure.root()).expect("prepared closure root");
        let frame = self
            .prepare_sample(
                root,
                SampleTarget::Frame(position),
                Some(inputs),
                scratch,
                Some(transport),
            )
            .and_then(SamplePicture::frame)
            .map_err(frozen_failure)?;
        if position.frame != root.position().frame
            && !frame.closure.nodes().iter().any(|node| {
                node.is_current_sample()
                    && mondrian_renderer::timeline_plan_requires_continuity(
                        node.evaluation().plan(),
                    )
            })
        {
            return Ok(None);
        }
        frame.admit(scratch, preflight).map(Some)
    }

    /// Resolve all source facts before registering surviving occurrences.
    /// Projection can remove an entire branch, so no abandoned view may
    /// advance the sequential preflight or claim a pixel reservation.
    fn prepare_sample(
        &self,
        root: &PreparedVisualFrameNode<PreparedTimelinePreviewEffectRoutes>,
        target: SampleTarget<'_>,
        inputs: Option<&OrderedPreviewSources>,
        scratch: &RefCell<TimelineCompositeScratch>,
        mut transport: Option<&mut OrderedTransport<'_, '_, '_>>,
    ) -> Result<SamplePicture<OrderedFrame>, PreviewTimelineAbort> {
        let authority = root.evaluation().execution_request();
        let evaluator = PreviewFrameEvaluator {
            scratch,
            generation: authority.generation(),
            cancellation: authority.cancellation(),
        };
        let mut prepare = |projection: Option<&auxiliary_projection::SourceProjection>| {
            let mut grain_abort = None;
            let evaluate =
                |program: &Arc<mondrian_renderer::PreparedVisualProgram>,
                 invocation: PreparedVisualFrameInvocation<'_>| {
                    let view = projection
                        .map(|projection| {
                            transport
                                .as_deref_mut()
                                .ok_or_else(|| "missing stage projection transport".to_owned())?
                                .views
                                .resolve(projection, program, invocation.instance_path)
                        })
                        .transpose()?;
                    let mut bind = |binding: PreviewGrainGraphBinding<'_>, graph| {
                        transport
                            .as_deref_mut()
                            .ok_or_else(|| unavailable("missing stage grain transport"))?
                            .bind_grain(
                                inputs.ok_or_else(|| unavailable("missing stage grain sources"))?,
                                authority.cancellation(),
                                binding,
                                graph,
                            )
                    };
                    let evaluation = evaluator
                        .evaluate(
                            view.as_ref().unwrap_or(program),
                            invocation,
                            self.title_assets.clone(),
                            &mut Some(&mut bind),
                            &mut grain_abort,
                        )
                        .map_err(|error| error.to_string())?;
                    Ok(match view {
                        Some(view) => evaluation.with_auxiliary_preview_program(view),
                        None => evaluation,
                    })
                };
            let resolution = root.execution_resolution();
            let color = root.color_context().clone();
            let closure = match target {
                SampleTarget::Prefix(input) => self
                    .range
                    .prepare_clip_effect_input(input, resolution, color, self.canvas, evaluate)
                    .map(SamplePicture::Frame)
                    .map_err(|e| e.to_string()),
                SampleTarget::Frame(position) => self
                    .range
                    .prepare_frame_for_targets(position, resolution, color, self.canvas, evaluate)
                    .map(SamplePicture::Frame)
                    .map_err(|e| e.to_string()),
                SampleTarget::Simulation(input) => {
                    use mondrian_renderer::PreparedSimulationPicture;
                    input.prepare(&self.range, self.canvas, evaluate).and_then(|picture| {
                        match picture {
                            PreparedSimulationPicture::Frame { closure, .. } => {
                                Ok(SamplePicture::Frame(closure))
                            }
                            PreparedSimulationPicture::Transparent {
                                resolution, sampling, ..
                            } => Ok(SamplePicture::Transparent(resolution, sampling)),
                            _ => Err("simulation could not prepare its visual source".into()),
                        }
                    })
                }
            };
            if let Some(abort) = grain_abort {
                return Err(abort);
            }
            let closure = match closure.map_err(unavailable)? {
                SamplePicture::Frame(closure) => closure,
                SamplePicture::Transparent(grid, sampling) => {
                    return Ok(SamplePicture::Transparent(grid, sampling))
                }
            };
            reject_auxiliary_visual_cycles(&closure)?;
            closure
                .try_map_payload(|_, _| Ok(PreparedTimelinePreviewEffectRoutes::default()))
                .map(SamplePicture::Frame)
        };
        let collect = |closure: &PreviewClosure| {
            let mut demands = Vec::new();
            collect_prepared_auxiliary_source_demands(closure, &mut demands)?;
            Ok(demands)
        };
        let closure = match prepare(None)? {
            SamplePicture::Frame(closure) => closure,
            SamplePicture::Transparent(grid, sampling) => {
                return Ok(SamplePicture::Transparent(grid, sampling))
            }
        };
        let demands = collect(&closure)?;
        let (closure, sources, projection) = if demands.is_empty()
            && closure.nodes().iter().all(|node| node.auxiliary_visual_sources().is_empty())
        {
            (closure, PreviewSourcePreparation::default(), None)
        } else {
            let closure = Arc::new(closure);
            let mut prepared = PreviewTimelinePreparation {
                source_definitions: None,
                original_closure: Arc::clone(&closure),
                closure,
                frozen_programs: self
                    .range
                    .programs()
                    .map(|(id, program)| (*id, Arc::clone(program)))
                    .collect(),
                unavailable_visual: Default::default(),
                unavailable_auxiliary: Vec::new(),
                projection_context: None,
                demands,
                state: PreviewPreparationState::Sources(Box::default()),
                author_snapshot: None,
                graph_budget: self.graph_budget,
                runtime_scale: self.runtime_scale,
                raster_requirement: self.raster_requirement,
                allow_interactive_approximation: false,
                allow_ordered: false,
                ordered: None,
            };
            let mut resolve = |request: &PreviewAuxiliaryAssetRequest| {
                inputs
                    .ok_or_else(|| unavailable("missing stage auxiliary sources"))?
                    .auxiliary_plan(request)
            };
            auxiliary_projection::prepare_sources_with(
                &mut prepared,
                scratch,
                self.maximum_program_bytes,
                &mut Some(&mut resolve),
                collect,
                |projection, _| prepare(Some(projection))?.frame(),
            )?;
            if matches!(target, SampleTarget::Simulation(_))
                && (!prepared.unavailable_visual.is_empty()
                    || !prepared.unavailable_auxiliary.is_empty())
            {
                return Err(history_error(
                    "simulation requires complete historical sources",
                ));
            }
            let PreviewPreparationState::Sources(sources) = prepared.state else {
                unreachable!("ordered source projection precedes execution")
            };
            drop(prepared.original_closure);
            (
                Arc::unwrap_or_clone(prepared.closure),
                *sources,
                prepared.projection_context,
            )
        };
        Ok(SamplePicture::Frame(OrderedFrame {
            closure,
            sources,
            projection,
        }))
    }

    fn render_frame(
        &self,
        frame: OrderedFrame,
        purpose: FramePurpose<'_>,
        range: RangeSession<'_>,
        scratch: &RefCell<TimelineCompositeScratch>,
        io: &mut OrderedTransport<'_, '_, '_>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
    ) -> Result<Option<SelectedFrame>, PreviewUnavailability> {
        let OrderedFrame { mut closure, mut sources, projection } = frame;
        let (sampling, historical) = match &purpose {
            FramePurpose::Viewer { sampling, .. } => (*sampling, false),
            FramePurpose::History { sampling, .. } => (*sampling, true),
        };
        let inputs = range.sources.ok_or_else(|| unavailable("missing source range"))?;
        let deadline = closure
            .node(closure.root())
            .expect("prepared root")
            .evaluation()
            .execution_request()
            .cancellation()
            .deadline();
        let demands = collect_prepared_visual_source_demands(&closure)?;
        // A transparent out-of-range sample owns validation evidence only.
        // Exact auxiliary keys must never be replaced by a later proxy choice.
        let mut auxiliary_keys = HashMap::new();
        for plan in sources.auxiliary.values() {
            if let Some(media) = &plan.media_request
                && let Some(previous) =
                    auxiliary_keys.insert(media.clone(), plan.validated_key.clone())
                && previous != plan.validated_key
            {
                return Err(unavailable(
                    "ordered Preview has conflicting frozen input keys",
                ));
            }
        }
        let transport = RefCell::new((&mut *io.client, &mut *io.control));
        let mut media = |request: PreviewTimelineMediaRequest| {
            let fetch = || {
                let key = match auxiliary_keys.get(&request) {
                    Some(key) => key.clone(),
                    None => inputs.media_key(&request)?,
                };
                let (client, control) = &mut *transport.borrow_mut();
                let frames = if historical {
                    let source = key.decode.source();
                    if !source.fingerprint().authorizes_reuse()
                        || mondrian_media::MediaFileFingerprint::capture(source.path())
                            != source.fingerprint()
                    {
                        return Err(unavailable(
                            "simulation child media changed after source admission",
                        ));
                    }
                    client.fetch_reference_frames(&[key], deadline, control)
                } else {
                    client.fetch(vec![key], deadline, control)
                }
                .map_err(|error| unavailable(error.to_string()))?;
                let [frame]: [_; 1] = frames
                    .try_into()
                    .map_err(|_| unavailable("ordered Preview received a different media batch"))?;
                Ok(frame)
            };
            match fetch() {
                Ok(frame) => PreviewTimelineMediaFrame::Ready(frame),
                Err(reason) => PreviewTimelineMediaFrame::Unavailable { reason },
            }
        };
        let mut title = |request: PreviewTimelineTitleRequest| {
            let identity = request.identity();
            let (client, control) = &mut *transport.borrow_mut();
            match client.fetch_title(
                crate::app::preview_title_task::PreviewTitleRasterRequest {
                    title: request.title,
                    author_resolution: request.author_resolution,
                    sample_aspect_ratio: request.sample_aspect_ratio,
                    title_safe_margin: request.title_safe_margin,
                    sampled_resolution: request.target_resolution,
                    working_color_space: request.working_color_space,
                },
                deadline,
                control,
            ) {
                Ok(raster) if raster.matches_request(identity) => {
                    PreviewTimelineTitleFrame::Ready(raster)
                }
                Ok(_) => PreviewTimelineTitleFrame::Unavailable {
                    reason: unavailable("ordered Preview title changed source identity"),
                },
                Err(error) => PreviewTimelineTitleFrame::Unavailable {
                    reason: unavailable(error.to_string()),
                },
            }
        };
        admit_prepared_preview_source_pixels(&mut sources, &demands, &mut media, &mut title)
            .map_err(frozen_failure)?;
        bind_ready_preview_domains(&mut closure, &sources)?;
        let mut history_bytes = 0;
        if let Some((bound, held)) = bind_simulations(
            &closure,
            &sources,
            scratch,
            io.control,
            Some(&mut *io.client),
            SimulationScope {
                viewer_budget: None,
                range: Some(range),
                blocked,
                projection_bytes: projection.as_ref().map_or(0, |p| p.bytes as u64),
            },
        )? {
            closure = bound;
            history_bytes = held;
        }
        let materialization = closure
            .conservative_cpu_materialization_active_bytes()
            .map_err(|error| unavailable(error.to_string()))?;
        let auxiliary =
            auxiliary_budget::estimate_prepared_auxiliary_working_set(&closure, &sources)?
                .working_bytes;
        let active = sources
            .title_bytes()
            .and_then(|titles| materialization.checked_add(titles))
            .and_then(|bytes| bytes.checked_add(history_bytes))
            .and_then(|bytes| bytes.checked_add(auxiliary as u64))
            .and_then(|bytes| {
                bytes.checked_add(projection.as_ref().map_or(0, |value| value.bytes as u64))
            })
            .ok_or_else(|| unavailable("ordered Preview working set overflowed"))?;
        scratch
            .borrow()
            .admit_cpu_active_working_set(active, TimelineCpuCompositePrecision::Float32)
            .map_err(|error| unavailable(error.to_string()))?;
        let reservation = io
            .client
            .reserve_auxiliary(auxiliary, projection.as_ref(), deadline, io.control)
            .map_err(|error| unavailable(error.to_string()))?;
        validate_auxiliary_working_reservation(auxiliary, reservation.as_ref())
            .map_err(|error| error.unavailability())?;
        if let Some(context) = &projection {
            context.validate().map_err(|error| error.unavailability())?;
        }
        let plates = clean_plate::prepare_with(
            &closure,
            scratch,
            clean_plate::Capture::Frozen(&mut |request, validated| match validated {
                Some(key) => Ok(key.clone()),
                None => inputs.media_key(request),
            }),
            &mut |node, input| {
                let frame = self
                    .prepare_sample(
                        node,
                        SampleTarget::Prefix(input),
                        Some(inputs),
                        scratch,
                        Some(io),
                    )?
                    .frame()?
                    .admit(scratch, None)?;
                let demands = collect_prepared_visual_source_demands(&frame.closure)?;
                Ok(clean_plate::ReferenceSources {
                    projection: frame.projection,
                    closure: Arc::new(frame.closure),
                    sources: frame.sources,
                    demands,
                })
            },
        )
        .map_err(frozen_failure)?;
        let definitions =
            PreviewProcessorSourceDefinitions::capture(&closure, self.canvas, |id| {
                self.range.program(id).cloned().ok_or_else(|| {
                    unavailable("ordered Preview source is outside the captured range")
                })
            })?;
        let closure = Arc::new(closure);
        let client = &mut *io.client;
        let control = &mut *io.control;
        let mut recipes =
            resolved_processor_sources(&closure, &sources, definitions, client.policy())?;
        recipes.freeze_processor_sources(|request| inputs.media_key(&request))?;
        let mut client = client.with_work(&recipes);
        // Only the requested frame contributes retained diagnostics and
        // feedback. All frames still validate their native results.
        let feedback_start = control.feedback_count();
        let (root_output, nested_facts) = execute_preview_closure(
            &closure,
            PreviewFrameInputs {
                simulation_bytes: history_bytes,
                sources: &sources,
                plates: &plates,
                range: Some(range),
                temporal_gpu_input_lease: None,
            },
            scratch,
            control,
            Some(&mut client),
            blocked,
        )?;
        let PreparedPreviewVisualOutput::Root { elements, .. } = root_output else {
            return Err(unavailable("ordered Preview expected a root composite"));
        };
        let root = closure.node(closure.root()).expect("prepared closure root");
        let resolution = root.execution_resolution();
        let mut elements = elements.unwrap_or_default();
        if historical
            && resolved_preview_presentation_quality(&elements) != FramePresentationQuality::Ready
        {
            return Err(unavailable("simulation received an inexact child frame"));
        }
        if let Some(context) = &projection {
            attach_projection_context(&mut elements, context, resolution, sampling);
        }
        let cpu = scratch.borrow().cpu_visual_execution_lease();
        let mut input_sources = PreviewTimelineProcessorSources::new(&mut client, Some(root), cpu);
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            root.evaluation().execution_request().generation(),
            root.evaluation().execution_request().continuity(),
            root.evaluation().execution_request().cancellation().clone(),
        );
        let mut execution = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
            authority,
            &mut input_sources,
        );
        let mut composite = || {
            crate::app::preview_cpu_execution::composite_resolved_preview_working_with_inputs(
                resolution.width,
                resolution.height,
                &elements,
                root.color_context(),
                sampling,
                &mut scratch.borrow_mut(),
                control,
                Some(&mut execution),
                None,
            )
            .map_err(|error| {
                *blocked = error.processor_blocked().map(Arc::clone);
                error.unavailability()
            })
        };
        let output = if history_bytes == 0 {
            composite()
        } else {
            let available = scratch.borrow().cpu_working_set_diagnostics().grant.max_active_bytes;
            let limit = available
                .checked_sub(history_bytes)
                .ok_or_else(|| unavailable("simulation exhausted the ordered Preview grant"))?;
            clean_plate::with_cpu_limit(scratch, limit, composite)
        }?;
        let FramePurpose::Viewer { facts: Some(facts), .. } = purpose else {
            control
                .discard_feedback_since(feedback_start)
                .map_err(|error| unavailable(error.to_string()))?;
            if let FramePurpose::History { output: destination, .. } = purpose {
                *destination = Some(output.frame);
            }
            return Ok(None);
        };
        facts.extend(nested_facts);
        facts.push(PreviewTimelineExecutionFact::Composite(
            output.composite_diagnostics,
        ));
        facts.extend(
            output
                .input_color_diagnostics
                .into_iter()
                .map(PreviewTimelineExecutionFact::ColorTransform),
        );
        facts.push(PreviewTimelineExecutionFact::ColorStage(
            output.input_color_stage_diagnostics,
        ));
        facts.push(PreviewTimelineExecutionFact::CpuExecution(
            output.execution_durations,
        ));
        Ok(Some(SelectedFrame {
            frame: output.frame,
            projection,
            evidence: plates.evidence_with_policy(true),
            key: viewer_preview_cache_key_for_resolved_plan(
                root.sequence_id(),
                resolution.width,
                resolution.height,
                &elements,
                root.color_context(),
                sampling,
            ),
        }))
    }
}

fn frozen_failure(abort: PreviewTimelineAbort) -> PreviewUnavailability {
    match abort {
        PreviewTimelineAbort::Unavailable(reason) => reason,
        PreviewTimelineAbort::Pending { dependency } => unavailable(format!(
            "ordered Preview received an unresolved frozen source: {dependency:?}"
        )),
    }
}

fn unavailable(reason: impl Into<String>) -> PreviewUnavailability {
    PreviewUnavailability::blocked(PreviewOutputStage::TimelineComposite, reason)
}
