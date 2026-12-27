//! A settled Preview attempt uses the shared ordered frame contract and the
//! existing Visual worker. It owns one selected working raster.

use super::*;
use crate::app::preview_access_mode::MediaPreviewKey;
use crate::app::preview_frame_store::PreviewOwnedWorkingFrame;
use crate::app::preview_processor_sources::{
    PreviewProcessorSourceClient, PreviewProcessorSourceDefinitions,
    PreviewTimelineProcessorSources,
};
use mondrian_effects::{EffectSequentialRender, EffectSequentialRenderPreflight};
use mondrian_playback::ViewerFrameWorkLease;
use mondrian_renderer::{PreparedVisualNestedRange, PreparedVisualRangeClosure};
use std::ops::RangeInclusive;
use std::sync::Mutex;

type ResolveMedia = dyn Fn(&PreviewTimelineMediaRequest) -> Result<MediaPreviewKey, PreviewUnavailability>
    + Send
    + Sync;

/// Frozen physical keys and the result reservation of this exact attempt.
/// Only the Visual worker takes the reservation, once it enters execution.
pub(in crate::app) struct OrderedPreviewSources {
    resolve_media: Box<ResolveMedia>,
    result: Mutex<Option<ViewerFrameWorkLease>>,
}

impl std::fmt::Debug for OrderedPreviewSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderedPreviewSources").finish_non_exhaustive()
    }
}

impl OrderedPreviewSources {
    pub(in crate::app) fn new(
        resolve_media: impl Fn(&PreviewTimelineMediaRequest) -> Result<MediaPreviewKey, PreviewUnavailability>
            + Send
            + Sync
            + 'static,
        result: ViewerFrameWorkLease,
    ) -> Self {
        Self {
            resolve_media: Box::new(resolve_media),
            result: Mutex::new(Some(result)),
        }
    }
}

pub(super) struct OrderedPreview {
    range: PreparedVisualRangeClosure,
    canvas: PreparedVisualChildCanvasPolicy,
}

/// Root traversal for a running Preview generation. The compositor bank
/// retains the per-occurrence cursors and native instances.
pub(in crate::app) struct OrderedPlayback {
    generation: u64,
    cancellation: mondrian_core::ExecutionCancellationToken,
    windows: Vec<RangeInclusive<i64>>,
    rendered_through: i64,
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
        sequence: &Sequence,
        sequences: &[Sequence],
        canvas: PreparedVisualChildCanvasPolicy,
        last: i64,
    ) -> Result<Self, PreviewUnavailability> {
        let last = mondrian_core::TimelineTime::from_frame_position(FramePosition::new(
            last,
            sequence.time_base(),
        ))
        .map_err(|error| unavailable(error.to_string()))?;
        let range = mondrian_renderer::prepare_bound_visual_range_closure(
            sequence,
            sequences,
            PreparedVisualNestedRange::Bounded { first: mondrian_core::TimelineTime::ZERO, last },
            |sequence| {
                if graph.cancellation.is_canceled() {
                    return Err("ordered Preview capture was canceled".to_owned());
                }
                graph.resolve_program(sequence).map_err(|error| error.detail().to_owned())
            },
        )
        .map_err(|error| unavailable(error.to_string()))?;
        Ok(Self { range, canvas })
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
        playback: Option<&mut Option<OrderedPlayback>>,
    ) -> Result<ResolvedPreviewTimeline, PreviewUnavailability> {
        let root = work.closure.node(work.closure.root()).expect("prepared closure root");
        let requested = root.position();
        let reservation = sources
            .result
            .lock()
            .map_err(|_| unavailable("ordered Preview reservation lock failed"))?
            .take()
            .ok_or_else(|| unavailable("ordered Preview attempt already entered"))?;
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
                    self.preflight(work, scratch, control)?;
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
                control.check().map_err(|error| unavailable(error.to_string()))?;
                let Some(closure) = self.prepare(
                    FramePosition::new(frame, requested.time_base),
                    work,
                    scratch,
                    None,
                )?
                else {
                    continue;
                };
                let pixels = self.render_frame(
                    closure,
                    work,
                    sources,
                    scratch,
                    control,
                    client,
                    blocked,
                    if frame == requested.frame {
                        Some(&mut facts)
                    } else {
                        None
                    },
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
        let ((frame, semantic_key), facts) = match result {
            Ok(result) => result?,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        finish.map_err(|error| unavailable(error.to_string()))?;
        control.check().map_err(|error| unavailable(error.to_string()))?;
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
            } else {
                *active = Some(OrderedPlayback {
                    generation: work.request().generation(),
                    cancellation: work.request().cancellation().clone(),
                    windows: initial_plan.expect("first Playback turn owns its plan"),
                    rendered_through: requested.frame,
                });
            }
        }
        Ok(ResolvedPreviewTimeline {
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
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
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
            control.check().map_err(|error| unavailable(error.to_string()))?;
            if self
                .prepare(
                    FramePosition::new(frame, requested.time_base),
                    work,
                    scratch,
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
        scratch: &RefCell<TimelineCompositeScratch>,
        mut preflight: Option<&mut EffectSequentialRenderPreflight>,
    ) -> Result<
        Option<PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>>,
        PreviewUnavailability,
    > {
        let root = work.closure.node(work.closure.root()).expect("prepared closure root");
        let authority = work.request();
        let closure = self
            .range
            .prepare_frame(
                position,
                root.execution_resolution(),
                root.color_context().clone(),
                self.canvas,
                |program, position, resolution, _, preview_scale| {
                    let extent = EffectFrameExtent::new(resolution.width, resolution.height);
                    scratch
                        .borrow_mut()
                        .prepare_timeline_frame_execution(
                            program,
                            TimelineFrameExecutionRequest::new(
                                TimelineEvaluationRequest::preview(position, preview_scale),
                                authority.generation(),
                                mondrian_effects::EffectExecutionContinuity::Discontinuous,
                                extent,
                                extent.full_frame_roi(),
                                authority.cancellation().clone(),
                            ),
                        )
                        .map(|frame| PreparedVisualFrameEvaluation::new(frame, ()))
                        .map_err(|error| error.to_string())
                },
            )
            .map_err(|error| unavailable(error.to_string()))?;
        if position.frame != root.position().frame
            && !closure.nodes().iter().any(|node| {
                mondrian_renderer::timeline_plan_requires_continuity(node.evaluation().plan())
            })
        {
            return Ok(None);
        }
        let scratch = scratch.borrow();
        let bytes = closure
            .conservative_cpu_materialization_active_bytes()
            .map_err(|error| unavailable(error.to_string()))?;
        scratch
            .admit_cpu_active_working_set(bytes, TimelineCpuCompositePrecision::Float32)
            .map_err(|error| unavailable(error.to_string()))?;
        closure
            .try_map_payload(|node, _| {
                PreparedTimelinePreviewEffectRoutes::prepare_ordered(
                    node,
                    &scratch,
                    preflight.as_deref_mut(),
                )
            })
            .map(Some)
            .map_err(|error| unavailable(error.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_frame(
        &self,
        mut closure: PreparedVisualFrameClosure<PreparedTimelinePreviewEffectRoutes>,
        work: &PreparedPreviewTimelineWork,
        inputs: &OrderedPreviewSources,
        scratch: &RefCell<TimelineCompositeScratch>,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
        client: &mut PreviewProcessorSourceClient<'_>,
        blocked: &mut Option<Arc<mondrian_effects::EffectProcessorFeedbackReceipt>>,
        facts: Option<&mut Vec<PreviewTimelineExecutionFact>>,
    ) -> Result<Option<(CpuColorFrame, PreviewOutputKey)>, PreviewUnavailability> {
        let mut sources = PreviewSourcePreparation::default();
        let deadline = work.request().cancellation().deadline();
        for demand in collect_prepared_visual_source_demands(&closure)? {
            match demand {
                PreparedPreviewSourceDemand::Media { request, role, .. } => {
                    if let Entry::Vacant(entry) = sources.media.entry(request.clone()) {
                        let key = (inputs.resolve_media)(&request)
                            .map_err(|error| role.failure(error, request.asset_id))?;
                        let frames = client
                            .fetch(vec![key], deadline, control)
                            .map_err(|error| unavailable(error.to_string()))?;
                        let [frame]: [_; 1] = frames.try_into().map_err(|_| {
                            unavailable("ordered Preview received a different media batch")
                        })?;
                        entry.insert(PreviewTimelineMediaFrame::Ready(frame));
                    }
                }
                PreparedPreviewSourceDemand::BasicTitle(request) => {
                    if let Entry::Vacant(entry) = sources.titles.entry(request.identity()) {
                        let raster = client
                            .fetch_title(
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
                            )
                            .map_err(|error| unavailable(error.to_string()))?;
                        if !raster.matches_request(*entry.key()) {
                            return Err(unavailable(
                                "ordered Preview title changed source identity",
                            ));
                        }
                        entry.insert(PreviewTimelineTitleFrame::Ready(raster));
                    }
                }
                PreparedPreviewSourceDemand::Auxiliary(_) => {
                    return Err(unavailable(
                        "ordered Preview does not admit auxiliary source dependencies",
                    ));
                }
            }
        }
        bind_ready_preview_domains(&mut closure, &sources)?;
        let materialization = closure
            .conservative_cpu_materialization_active_bytes()
            .map_err(|error| unavailable(error.to_string()))?;
        let active = sources
            .title_bytes()
            .and_then(|titles| materialization.checked_add(titles))
            .ok_or_else(|| unavailable("ordered Preview working set overflowed"))?;
        scratch
            .borrow()
            .admit_cpu_active_working_set(active, TimelineCpuCompositePrecision::Float32)
            .map_err(|error| unavailable(error.to_string()))?;
        let definitions =
            PreviewProcessorSourceDefinitions::capture(&closure, self.canvas, |id| {
                self.range.program(id).cloned().ok_or_else(|| {
                    unavailable("ordered Preview source is outside the captured range")
                })
            })?;
        let closure = Arc::new(closure);
        let mut recipes =
            resolved_processor_sources(&closure, &sources, definitions, client.policy())?;
        recipes.freeze_processor_sources(|request| (inputs.resolve_media)(&request))?;
        let mut client = client.with_work(&recipes);
        // Only the requested frame contributes retained diagnostics and
        // feedback. All frames still validate their native results.
        let feedback_start = control.feedback_count();
        let (root_output, nested_facts) = execute_preview_closure(
            &closure,
            work,
            scratch,
            control,
            Some(&mut client),
            None,
            blocked,
            None,
        )?;
        let PreparedPreviewVisualOutput::Root { elements, .. } = root_output else {
            return Err(unavailable("ordered Preview expected a root composite"));
        };
        let root = closure.node(closure.root()).expect("prepared closure root");
        let resolution = root.execution_resolution();
        let elements = elements.unwrap_or_default();
        let sampling = work.sampling;
        let cpu = scratch.borrow().cpu_visual_execution_lease();
        let mut input_sources = PreviewTimelineProcessorSources::new(&mut client, Some(root), cpu);
        let authority = mondrian_renderer::TimelineFrameExecutionAuthority::new(
            work.request().generation(),
            work.request().continuity(),
            work.request().cancellation().clone(),
        );
        let mut execution = mondrian_renderer::TimelineProcessorInputExecution::with_sources(
            authority,
            &mut input_sources,
        );
        let output =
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
            })?;
        let Some(facts) = facts else {
            control
                .discard_feedback_since(feedback_start)
                .map_err(|error| unavailable(error.to_string()))?;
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
        Ok(Some((
            output.frame,
            viewer_preview_cache_key_for_resolved_plan(
                root.sequence_id(),
                resolution.width,
                resolution.height,
                &elements,
                root.color_context(),
                sampling,
            ),
        )))
    }
}

fn unavailable(reason: impl Into<String>) -> PreviewUnavailability {
    PreviewUnavailability::blocked(PreviewOutputStage::TimelineComposite, reason)
}
