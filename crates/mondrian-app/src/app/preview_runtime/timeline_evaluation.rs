//! Production Adapter for UI-independent prepared Preview materialization.

use std::sync::Arc;

use super::*;
use crate::app::preview_timeline_execution::auxiliary_projection::PreviewAuxiliaryProjectionContext;
use crate::app::preview_timeline_execution::{
    resolve_preview_timeline_with_programs_and_observer, PreparedPreviewTimelineWork,
    PreviewGrainGraphBinding, PreviewTimelineExecutionBinding, PreviewTimelineExecutionFact,
    PreviewTimelineFrameRequest, PreviewTimelineMediaRequest, PreviewTimelinePendingDependency,
    PreviewTimelinePreparation, PreviewTimelineResolution, PreviewTimelineSourceAdapters,
    PreviewTimelineTitleRequest, PreviewTimelineWorkPoll,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct AuxiliaryAdvisoryScope {
    key: FrameEvaluationKey,
    session: AuthoringSessionId,
    intent: crate::app::preview_execution::PreviewPlaybackIntent,
    generation: u64,
}

pub(super) struct CurrentAuxiliaryAdvisory {
    scope: AuxiliaryAdvisoryScope,
    output_key: PreviewOutputKey,
    context: Arc<PreviewAuxiliaryProjectionContext>,
}

/// Reconstruct the media timeline dependency for consumers that keep
/// branch-local pending handling.
fn media_pending_dependency_from_wait(
    dependencies: &[EvaluationDependency],
) -> Option<PreviewTimelinePendingDependency> {
    dependencies.iter().find_map(EvaluationDependency::media_key).map(|key| {
        PreviewTimelinePendingDependency::Media {
            asset_id: key.asset_id,
            wait: crate::app::preview_timeline_execution::PreviewTimelineMediaWait::Producer,
        }
    })
}

fn clean_plate_media_configuration(
    request: &PreviewTimelineMediaRequest,
) -> PreviewTimelineMediaRequest {
    let mut configuration = request.clone();
    configuration.source_sample =
        mondrian_core::SourceSampleTarget::covering(mondrian_core::TimelineTime::ZERO);
    configuration
}

fn retarget_clean_plate_media(
    key: &MediaPreviewKey,
    sample: mondrian_core::SourceSampleTarget,
) -> Result<MediaPreviewKey, PreviewUnavailability> {
    let mut retargeted = key.clone();
    retargeted.decode = key.decode.at_source_sample(sample).map_err(|error| {
        PreviewUnavailability::blocked(PreviewOutputStage::MediaResolution, error.to_string())
    })?;
    Ok(retargeted)
}

fn evaluation_projection(
    evaluation: &ResolvedFrameEvaluation,
) -> Option<&Arc<PreviewAuxiliaryProjectionContext>> {
    crate::app::preview_auxiliary::resolved_auxiliary_projection(&evaluation.elements).or_else(
        || {
            evaluation.dependencies.iter().find_map(|dependency| match dependency {
                EvaluationDependency::OrderedProjection(context) => Some(context),
                _ => None,
            })
        },
    )
}

impl<O: Clone> PreviewProductionRuntime<O> {
    /// Shared Asset authority for current evaluation, prefetch, and preroll.
    pub(super) fn resolve_auxiliary_asset(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        request: &crate::app::preview_auxiliary::PreviewAuxiliaryAssetRequest,
    ) -> Result<
        crate::app::preview_auxiliary::PreviewAuxiliaryAssetPlan,
        crate::app::preview_auxiliary::PreviewAuxiliaryAssetError,
    > {
        let mondrian_core::VisualSourceReference::Asset { asset_id, .. } = request.reference else {
            return Err(PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "auxiliary picture source is unbound",
            )
            .into());
        };
        let authoring = snapshot.authoring().ok_or_else(|| {
            PreviewUnavailability::blocked(
                PreviewOutputStage::MediaResolution,
                "auxiliary source requires the project Asset Library",
            )
        })?;
        let asset = authoring
            .asset_library()
            .get_asset(asset_id)
            .map_err(|error| {
                PreviewUnavailability::failed(
                    PreviewOutputStage::MediaResolution,
                    error.to_string(),
                )
            })?
            .ok_or_else(|| {
                crate::app::preview_auxiliary::PreviewAuxiliaryAssetError::SourceUnavailable(
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::MediaResolution,
                        format!("auxiliary Asset {asset_id} does not exist in the project library"),
                    ),
                )
            })?;
        crate::app::preview_auxiliary::resolve_preview_auxiliary_asset(
            request,
            &asset,
            self.hardware_decode_admission.get(),
        )
    }

    /// Acquire one frame evaluation through the single authoritative entry.
    ///
    /// This is the only path that may call [`Self::resolve_timeline`]; every
    /// consumer (GPU production, presentation arbitration, and later headless)
    /// must go through here so one semantic evaluation has exactly one
    /// producer. Ready evaluations are deduplicated by [`FrameEvaluationKey`]
    /// in the bounded working set; repeated acquires for the same picture do
    /// not re-resolve.
    pub(super) fn acquire_frame_evaluation(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        width: u32,
        height: u32,
        color_context: ProgramColorContext,
        evaluation_key: FrameEvaluationKey,
    ) -> FrameResolutionOutcome {
        self.synchronize_visual_program_authoring_session(snapshot);
        let advisory_scope = self.auxiliary_advisory_scope(snapshot, evaluation_key);
        if advisory_scope.is_some() {
            self.current_auxiliary_advisory.borrow_mut().take();
        }
        let clock = self.evaluation_working_set_clock.get();
        let cached = self.evaluation_working_set.borrow_mut().get(evaluation_key, clock);
        if let Some(evaluation) = cached {
            if self.auxiliary_evaluation_sources_are_current(snapshot, &evaluation)
                && evaluation.dependencies.iter().all(|dependency| match dependency {
                    EvaluationDependency::GrainSource(key) => {
                        super::grain_calibration::grain_source_is_current(snapshot, key)
                    }
                    EvaluationDependency::MediaProducer(_)
                    | EvaluationDependency::OrderedProjection(_) => true,
                    EvaluationDependency::CleanPlate(evidence) => {
                        self.clean_plate_sources_are_current(snapshot, proxy_demands, evidence)
                    }
                })
            {
                bump(&self.metrics.timeline_evaluation_hits);
                self.request_timeline_render_cache_lookup(&evaluation);
                self.publish_auxiliary_advisory(advisory_scope, &evaluation);
                return FrameResolutionOutcome::Ready(evaluation);
            }
            self.evaluation_working_set.borrow_mut().invalidate_key(evaluation_key);
        }
        let request_priority = if snapshot.transport().is_speculative_preparation() {
            MediaPreviewRequestPriority::Prefetch
        } else {
            MediaPreviewRequestPriority::Current
        };
        self.evaluation_working_set.borrow_mut().discard_incompatible_preparation(
            evaluation_key,
            self.execution.borrow().generation(),
            snapshot
                .authoring()
                .map(PreviewAuthoringSnapshot::visual_author_snapshot_identity),
            self.heterogeneous_effect_decision.get().cpu_prefix_grant().graph_execution(),
        );
        if let Some(dependencies) = self
            .evaluation_working_set
            .borrow_mut()
            .waiting_for(evaluation_key, request_priority)
            && let Some(dependency) = media_pending_dependency_from_wait(&dependencies)
        {
            bump(&self.metrics.timeline_evaluation_wait_hits);
            // Presentation resets the per-turn level before acquiring an
            // evaluation. A retained producer wait is still backed by the
            // Broker even though timeline resolution is intentionally
            // deduplicated, so reassert the level on every cache hit.
            self.execution.borrow_mut().set_pending(true);
            return FrameResolutionOutcome::Pending(dependency);
        }
        bump(&self.metrics.timeline_evaluation_misses);
        self.bump_timeline_resolve_count();
        let (preparation, prior_dependencies) = self
            .evaluation_working_set
            .borrow_mut()
            .take_preparation(evaluation_key)
            .map_or_else(
                || (None, Arc::from([])),
                |(prepared, dependencies)| (Some(prepared), dependencies),
            );
        let (resolution, mut dependencies, pending_dependencies) = self.resolve_timeline(
            snapshot,
            proxy_demands,
            PreviewTimelineFrameRequest::new(
                sequence,
                snapshot
                    .authoring()
                    .map(PreviewAuthoringSnapshot::sequences)
                    .unwrap_or_default(),
                frame,
                Resolution { width, height },
                self.execution_scale(snapshot),
                color_context,
            )
            .with_raster_requirement(self.raster_requirement.get())
            .with_interactive_approximation(
                self.raster_requirement.get() == PreviewRasterRequirement::Viewer
                    && !snapshot.transport().is_speculative_preparation()
                    && !snapshot.transport().is_playing()
                    && snapshot.transport().seek_source()
                        == crate::app::ui_actions::TimelineSeekSource::PointerDrag,
            )
            .with_ordered(if snapshot.transport().is_playing() {
                // The immediate successor can continue the same traversal.
                // Farther lookahead may not consume its mutable cursor.
                !snapshot.transport().is_lookahead_preparation()
                    && snapshot.transport().playback_direction()
                        == mondrian_media::PreviewPlaybackDirection::Forward
            } else {
                snapshot.transport().seek_source()
                    == crate::app::ui_actions::TimelineSeekSource::Settled
            }),
            preparation,
            prior_dependencies,
        );
        match resolution {
            PreviewTimelineResolution::Ready(resolved) => {
                if let Some(context) = resolved.ordered_projection {
                    if !self.auxiliary_projection_sources_are_current(snapshot, &context) {
                        return FrameResolutionOutcome::Unavailable(
                            PreviewUnavailability::blocked(
                                PreviewOutputStage::MediaResolution,
                                "ordered auxiliary sources changed during Preview execution",
                            ),
                        );
                    }
                    dependencies.push(EvaluationDependency::OrderedProjection(context));
                }
                if let Some(plates) = resolved.ordered_plates {
                    dependencies.push(EvaluationDependency::CleanPlate(plates));
                }
                if !dependencies.iter().all(|source| match source {
                    EvaluationDependency::CleanPlate(evidence) => {
                        self.clean_plate_sources_are_current(snapshot, proxy_demands, evidence)
                    }
                    _ => true,
                }) {
                    return FrameResolutionOutcome::Unavailable(PreviewUnavailability::blocked(
                        PreviewOutputStage::MediaResolution,
                        "Clean Plate reference sources changed during Preview execution",
                    ));
                }
                let plan = resolved.plan;
                if let Err(reason) =
                    crate::app::preview_auxiliary::admit_resolved_auxiliary_projection(
                        &plan.elements,
                        &mut self.frame_store.borrow_mut(),
                    )
                {
                    return FrameResolutionOutcome::Unavailable(reason);
                }
                let resolved_quality = match resolved_preview_presentation_quality(&plan.elements) {
                    mondrian_playback::FramePresentationQuality::Ready => {
                        ResolvedFrameQuality::Full
                    }
                    mondrian_playback::FramePresentationQuality::Degraded => {
                        ResolvedFrameQuality::Half
                    }
                };
                let reuse_policy = if plan.cache_reusable {
                    EvaluationReusePolicy::Reusable
                } else {
                    EvaluationReusePolicy::Transient
                };
                let evaluation = Arc::new(ResolvedFrameEvaluation {
                    processor_sources: plan.processor_sources,
                    working: plan.working,
                    cpu_materialization_active_bytes: plan.cpu_materialization_active_bytes,
                    key: evaluation_key,
                    output_key: plan.cache_key.with_playback_scale(evaluation_key.runtime_scale),
                    elements: plan.elements.into(),
                    color_context: plan.color_context,
                    resolved_quality,
                    reuse_policy,
                    approximation: plan.approximation,
                    dependencies: dependencies.into(),
                    render_cache_identity: plan.render_cache_identity,
                    sampling: plan.sampling,
                });
                // Far cold-source activation exists only to build native
                // import/color backend objects. Inserting it into the
                // four-entry ordinary LRU would evict the staged immediate
                // successor just before its current-frame promotion.
                if !snapshot.transport().is_cold_activation_preparation() {
                    let clock = self.evaluation_working_set_clock.get();
                    self.evaluation_working_set.borrow_mut().insert(
                        evaluation_key,
                        Arc::clone(&evaluation),
                        clock,
                    );
                    self.evaluation_working_set_clock.set(clock.saturating_add(1));
                }
                self.request_timeline_render_cache_lookup(&evaluation);
                self.publish_auxiliary_advisory(advisory_scope, &evaluation);
                FrameResolutionOutcome::Ready(evaluation)
            }
            PreviewTimelineResolution::Empty => FrameResolutionOutcome::Empty,
            PreviewTimelineResolution::Pending { dependency, preparation } => {
                let memoized = match &dependency {
                    PreviewTimelinePendingDependency::Media { wait, .. }
                        if *wait
                            == crate::app::preview_timeline_execution::PreviewTimelineMediaWait::Producer =>
                    {
                        true
                    }
                    PreviewTimelinePendingDependency::Media { .. }
                    | PreviewTimelinePendingDependency::BasicTitle(_)
                    | PreviewTimelinePendingDependency::Execution { .. }
                    | PreviewTimelinePendingDependency::Temporal { .. } => false,
                };
                let mut working_set = self.evaluation_working_set.borrow_mut();
                if let Some(preparation) = preparation {
                    working_set.insert_preparing(
                        evaluation_key,
                        request_priority,
                        dependencies.into(),
                        pending_dependencies.into(),
                        memoized,
                        preparation,
                        clock,
                    );
                    self.evaluation_working_set_clock.set(clock.saturating_add(1));
                } else if memoized && !pending_dependencies.is_empty() {
                    working_set.insert_waiting(
                        evaluation_key,
                        request_priority,
                        pending_dependencies.into(),
                    );
                }
                FrameResolutionOutcome::Pending(dependency)
            }
            PreviewTimelineResolution::Unavailable { reason } => {
                FrameResolutionOutcome::Unavailable(reason)
            }
        }
    }

    fn auxiliary_advisory_scope(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        key: FrameEvaluationKey,
    ) -> Option<AuxiliaryAdvisoryScope> {
        let transport = snapshot.transport();
        if transport.is_speculative_preparation()
            || self.transport_epoch.get() != Some(transport.epoch())
            || key.frame != transport.current_frame().max(0)
        {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let sequence = authoring.active_sequence()?;
        if key.sequence_id != sequence.id
            || key.sequence_revision != sequence.revision
            || key.author_generation != authoring.author_generation()
        {
            return None;
        }
        Some(AuxiliaryAdvisoryScope {
            key,
            session: authoring.session_id(),
            intent: transport.playback_intent(),
            generation: self.execution.borrow().generation(),
        })
    }

    fn publish_auxiliary_advisory(
        &self,
        scope: Option<AuxiliaryAdvisoryScope>,
        evaluation: &ResolvedFrameEvaluation,
    ) {
        let Some(scope) = scope.filter(|_| evaluation.output_key.requires_auxiliary_revalidation)
        else {
            return;
        };
        if let Some(context) = evaluation_projection(evaluation) {
            self.current_auxiliary_advisory.replace(Some(CurrentAuxiliaryAdvisory {
                scope,
                output_key: evaluation.output_key.clone(),
                context: Arc::clone(context),
            }));
        }
    }

    pub(crate) fn current_auxiliary_advisory(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
    ) -> Option<Arc<PreviewAuxiliaryProjectionContext>> {
        let current = self.current_auxiliary_advisory.borrow();
        let advisory = current.as_ref().filter(|advisory| !advisory.context.notices.is_empty())?;
        let key = advisory.scope.key;
        if self.auxiliary_advisory_scope(snapshot, key)? != advisory.scope {
            return None;
        }
        let authoring = snapshot.authoring()?;
        let (_, width, height, color_space) = self
            .resolve_preview_generation_contract(snapshot, authoring, authoring.active_sequence()?)
            .ok()?;
        (key.width == width
            && key.height == height
            && key.display_color_space == color_space
            && key.display_contract_identity == self.display_snapshot_identity.get()
            && key.raster_requirement == self.raster_requirement.get()
            && key.runtime_scale == self.execution_scale(snapshot))
        .then(|| Arc::clone(&advisory.context))
    }

    /// Check source facts for a retained static GPU artifact using its admitted
    /// metadata. This can reuse the artifact after decoded inputs have retired.
    pub(super) fn can_reuse_auxiliary_gpu_output(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        output_key: &PreviewOutputKey,
        adaptation: &RenderMonitorAdaptation,
    ) -> bool {
        let current = self.current_auxiliary_advisory.borrow();
        let Some(advisory) = current.as_ref() else {
            return false;
        };
        let (tap, settings) = self.viewer_signal_monitoring.get();
        self.auxiliary_advisory_scope(snapshot, advisory.scope.key) == Some(advisory.scope)
            && advisory
                .output_key
                .with_monitor_adaptation(adaptation)
                .with_signal_monitoring(tap, settings)
                == *output_key
            && self.auxiliary_projection_sources_are_current(snapshot, &advisory.context)
    }

    fn auxiliary_projection_sources_are_current(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        context: &PreviewAuxiliaryProjectionContext,
    ) -> bool {
        context.available_queries.iter().all(|(request, expected)| {
            matches!(self.resolve_auxiliary_asset(snapshot, request), Ok(current) if &current == expected)
        }) && context.unavailable_queries.iter().all(|request| {
            matches!(self.resolve_auxiliary_asset(snapshot, request), Err(reason) if reason.permits_missing_source_fallback())
        })
    }

    fn clean_plate_sources_are_current(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        evidence: &crate::app::preview_timeline_execution::CleanPlateSourceEvidence,
    ) -> bool {
        let Some(authoring) = snapshot.authoring() else {
            return false;
        };
        if !evidence.sequences.iter().all(|&(id, revision)| {
            authoring
                .sequences()
                .iter()
                .any(|sequence| sequence.id == id && sequence.revision == revision)
        }) {
            return false;
        }
        if !evidence.auxiliary.iter().all(|(request, expected)| {
            matches!(self.resolve_auxiliary_asset(snapshot, request), Ok(current) if &current == expected)
        }) || !evidence.unavailable_auxiliary.iter().all(|request| {
            matches!(self.resolve_auxiliary_asset(snapshot, request), Err(reason) if reason.permits_missing_source_fallback())
        }) {
            return false;
        }
        let mut current_media = HashMap::new();
        let intent = if evidence.ordered {
            MediaKeyIntent::OrderedRecipe
        } else {
            MediaKeyIntent::Demand {
                quality: crate::app::preview_quality::preview_representation_quality(
                    self.execution_scale(snapshot),
                ),
                proxy_demands,
                record_color_rejection: false,
                request_missing_proxy_generation: false,
            }
        };
        evidence.media.iter().all(|(request, expected)| {
            // Revalidate the physical revision once per source configuration.
            // Each comparison still checks the exact source sample.
            let current =
                current_media.entry(clean_plate_media_configuration(request)).or_insert_with(
                    || self.media_preview_key_for_timeline_request(snapshot, request, intent),
                );
            let Ok(current) = current else { return false };
            retarget_clean_plate_media(current, request.source_sample)
                .is_ok_and(|retargeted| &retargeted == expected)
        })
    }

    fn request_timeline_render_cache_lookup(&self, evaluation: &ResolvedFrameEvaluation) {
        if let Some(identity) = evaluation.render_cache_identity {
            let _ = self
                .timeline_render_cache
                .borrow()
                .request_lookup(identity, evaluation.color_context.working_color_space());
        }
    }

    fn auxiliary_evaluation_sources_are_current(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        evaluation: &ResolvedFrameEvaluation,
    ) -> bool {
        use crate::app::preview_auxiliary::PreviewAuxiliaryEvidence;

        let projection = evaluation_projection(evaluation);
        if projection.is_some_and(|context| {
            !self.auxiliary_projection_sources_are_current(snapshot, context)
        }) {
            return false;
        }
        let mut bindings = Vec::new();
        for element in evaluation.elements.iter() {
            crate::app::preview_auxiliary::collect_auxiliary_bindings(element, &mut bindings);
        }
        let mut observed = std::collections::HashMap::new();
        for binding in bindings {
            for source in &binding.sources {
                match &source.evidence {
                    PreviewAuxiliaryEvidence::Asset(asset) if projection.is_none() => {
                        let current = observed.entry(&asset.request).or_insert_with(|| {
                            self.resolve_auxiliary_asset(snapshot, &asset.request)
                        });
                        if !matches!(current, Ok(plan) if plan == &asset.plan) {
                            return false;
                        }
                    }
                    PreviewAuxiliaryEvidence::Asset(_) => {}
                    PreviewAuxiliaryEvidence::Visual(visual) => {
                        if matches!(
                            visual.address,
                            mondrian_renderer::PreparedVisualAuxiliaryAddress::DataPlane(_)
                        ) && !source
                            .frame
                            .as_ref()
                            .and_then(|frame| frame.source_key())
                            .is_some_and(|key| {
                                super::grain_calibration::grain_source_is_current(snapshot, key)
                            })
                        {
                            return false;
                        }
                        if !snapshot.authoring().is_some_and(|authoring| {
                            authoring.sequences().iter().any(|sequence| {
                                sequence.id == visual.sequence_id
                                    && sequence.revision == visual.revision
                            })
                        }) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    pub(super) fn bump_timeline_resolve_count(&self) {
        bump(&self.metrics.timeline_resolve_count);
    }

    /// Test-only alias for resolving the timeline directly.
    ///
    /// Production code must use [`Self::acquire_frame_evaluation`]; this seam
    /// exists so unit tests can drive the raw timeline contract without
    /// bypassing the coordinator's resolve accounting.
    #[cfg(test)]
    pub(super) fn resolve_timeline_for_test(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        sequence: &Sequence,
        frame: i64,
        width: u32,
        height: u32,
        color_context: ProgramColorContext,
        preparation: Option<Box<PreviewTimelinePreparation>>,
    ) -> PreviewTimelineResolution {
        self.bump_timeline_resolve_count();
        self.synchronize_visual_program_authoring_session(snapshot);
        self.resolve_timeline(
            snapshot,
            proxy_demands,
            PreviewTimelineFrameRequest::new(
                sequence,
                snapshot
                    .authoring()
                    .map(PreviewAuthoringSnapshot::sequences)
                    .unwrap_or_default(),
                frame,
                Resolution { width, height },
                self.execution_scale(snapshot),
                color_context,
            )
            .with_raster_requirement(self.raster_requirement.get()),
            preparation,
            Arc::from([]),
        )
        .0
    }

    /// Invalidate exact media dependents and report a released candidate wait.
    pub(super) fn invalidate_evaluations_for_media_key(&self, key: &MediaPreviewKey) -> bool {
        self.evaluation_working_set.borrow_mut().invalidate_for_media_key(key)
    }

    /// Resolve the timeline exactly once per miss.
    ///
    /// Module-private by design: the evaluation coordinator is the only
    /// authoritative producer. Consumers must go through
    /// [`Self::acquire_frame_evaluation`]; a future consumer that needs the
    /// raw timeline result must be wired through the coordinator instead of
    /// calling this directly.
    fn resolve_timeline(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        proxy_demands: &dyn PreviewProxyDemandSink,
        request: PreviewTimelineFrameRequest<'_>,
        preparation: Option<Box<PreviewTimelinePreparation>>,
        prior_dependencies: Arc<[EvaluationDependency]>,
    ) -> (
        PreviewTimelineResolution,
        Vec<EvaluationDependency>,
        Vec<EvaluationDependency>,
    ) {
        let media_dependencies = RefCell::new(prior_dependencies.to_vec());
        let observed_media = RefCell::new(
            prior_dependencies
                .iter()
                .filter_map(|dependency| match dependency {
                    EvaluationDependency::MediaProducer(key) => Some(key.clone()),
                    _ => None,
                })
                .collect::<std::collections::HashSet<_>>(),
        );
        let pending_dependencies = RefCell::new(Vec::new());
        let observed_keys = RefCell::new(Vec::new());
        let observe = |dependency: EvaluationDependency, pending: bool| {
            let mut dependencies = media_dependencies.borrow_mut();
            let first_observation = match &dependency {
                EvaluationDependency::MediaProducer(key) => {
                    observed_media.borrow_mut().insert(key.clone())
                }
                _ => !dependencies.contains(&dependency),
            };
            if first_observation {
                dependencies.push(dependency.clone());
            }
            if pending {
                let mut pending = pending_dependencies.borrow_mut();
                if !pending.contains(&dependency) {
                    pending.push(dependency);
                }
            }
        };
        let mut media_frame = |request: PreviewTimelineMediaRequest| {
            observed_keys.borrow_mut().clear();
            let result =
                self.media_frame_for_plan_observing_key(snapshot, proxy_demands, request, |key| {
                    let dependency = EvaluationDependency::MediaProducer(key.clone());
                    observe(dependency.clone(), false);
                    observed_keys.borrow_mut().push(dependency);
                });
            if matches!(
                &result,
                crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Pending { .. }
            ) || matches!(&result, crate::app::preview_timeline_execution::PreviewTimelineMediaFrame::Ready(frame)
                    if frame.presentation_quality() == mondrian_playback::FramePresentationQuality::Degraded)
            {
                let mut pending = pending_dependencies.borrow_mut();
                for dependency in observed_keys.borrow().iter() {
                    if !pending.contains(dependency) {
                        pending.push(dependency.clone());
                    }
                }
            }
            result
        };
        let mut title_frame =
            |request: PreviewTimelineTitleRequest| self.title_frame_for_plan(request);
        let mut frozen_media = HashMap::new();
        let mut freeze_media =
            |request: &PreviewTimelineMediaRequest, validated: Option<&MediaPreviewKey>| {
                let key = match validated {
                    Some(key) => key.clone(),
                    None => {
                        // A reference window may contain thousands of samples
                        // from the same admitted file and stream.
                        let frozen = frozen_media
                            .entry(clean_plate_media_configuration(request))
                            .or_insert_with(|| {
                                let policy = self.media_source_work_policy(snapshot);
                                let intent = self.observed_media_intent(
                                    snapshot,
                                    proxy_demands,
                                    policy.access_mode,
                                );
                                self.media_preview_key_for_timeline_request(
                                    snapshot, request, intent,
                                )
                            });
                        let frozen = frozen.as_ref().map_err(Clone::clone)?;
                        retarget_clean_plate_media(frozen, request.source_sample)?
                    }
                };
                observe(EvaluationDependency::MediaProducer(key.clone()), false);
                Ok(key)
            };
        let mut auxiliary_asset =
            |request: &crate::app::preview_auxiliary::PreviewAuxiliaryAssetRequest| {
                self.resolve_auxiliary_asset(snapshot, request)
            };
        let Some(author_snapshot) = snapshot
            .authoring()
            .map(PreviewAuthoringSnapshot::visual_author_snapshot_identity)
        else {
            return (
                PreviewTimelineResolution::Unavailable {
                    reason: PreviewUnavailability::no_content(
                        PreviewOutputStage::Project,
                        "Timeline resolution requires an Authoring Snapshot",
                    ),
                },
                Vec::new(),
                Vec::new(),
            );
        };
        let (generation, cancellation) = {
            let execution = self.execution.borrow();
            (execution.generation(), execution.generation_cancellation())
        };
        let heterogeneous_graph_budget =
            self.heterogeneous_effect_decision.get().cpu_prefix_grant().graph_execution();
        let mut execute = |work: Arc<PreparedPreviewTimelineWork>| {
            {
                let mut dependencies = media_dependencies.borrow_mut();
                dependencies.retain(|dependency| {
                    !matches!(dependency, EvaluationDependency::CleanPlate(_))
                });
                if let Some(evidence) = work.clean_plate_evidence() {
                    dependencies.push(EvaluationDependency::CleanPlate(Arc::clone(evidence)));
                }
            }
            self.execute_prepared_timeline_work(snapshot, work)
        };
        let mut grain_binding = |binding: PreviewGrainGraphBinding<'_>, graph| {
            self.bind_preview_grain_graph(
                snapshot,
                binding,
                graph,
                super::grain_calibration::PreviewGrainBindingUse::Materialize(&cancellation),
                |key, pending| observe(EvaluationDependency::GrainSource(key.clone()), pending),
            )
        };
        let resolution = resolve_preview_timeline_with_programs_and_observer(
            request.with_title_assets(self.title_assets.borrow().names()),
            PreviewTimelineSourceAdapters::new(&mut media_frame, &mut title_frame)
                .with_frozen_media(&mut freeze_media)
                .with_auxiliary_assets(&mut auxiliary_asset)
                .with_grain_binding(&mut grain_binding)
                .with_execution(&mut execute),
            PreviewTimelineExecutionBinding::new(
                &self.visual_programs,
                &self.scratch,
                generation,
                cancellation.clone(),
                author_snapshot,
                &self.visual_dependencies,
                heterogeneous_graph_budget,
            ),
            preparation,
        );
        match &resolution {
            PreviewTimelineResolution::Ready(resolved) => {
                for fact in &resolved.facts {
                    self.record_timeline_execution_fact(fact);
                }
            }
            PreviewTimelineResolution::Pending { dependency, .. } => match dependency {
                PreviewTimelinePendingDependency::Execution { .. } => {
                    self.execution.borrow_mut().set_pending(true);
                }
                PreviewTimelinePendingDependency::Media { asset_id, wait } => {
                    let wait = match wait {
                        crate::app::preview_timeline_execution::PreviewTimelineMediaWait::Producer => "producer",
                        crate::app::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission => "admission_retry",
                    };
                    tracing::trace!(%asset_id, wait, "viewer Timeline is waiting for media");
                }
                PreviewTimelinePendingDependency::BasicTitle(request_identity) => {
                    tracing::trace!(
                        request_identity = %request_identity,
                        "viewer Timeline is waiting for Basic Title generation"
                    );
                }
                PreviewTimelinePendingDependency::Temporal { clip_id, pending_sources } => {
                    tracing::trace!(
                        %clip_id,
                        pending_sources,
                        "viewer Timeline is waiting for a complete temporal source set"
                    );
                }
            },
            PreviewTimelineResolution::Unavailable { reason } => {
                tracing::debug!(
                    code = reason.code(),
                    detail = reason.detail(),
                    "viewer Timeline resolution failed"
                );
            }
            PreviewTimelineResolution::Empty => {}
        }
        (
            resolution,
            media_dependencies.into_inner(),
            pending_dependencies.into_inner(),
        )
    }

    pub(super) fn execute_prepared_timeline_work(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        work: Arc<PreparedPreviewTimelineWork>,
    ) -> PreviewTimelineWorkPoll {
        let unavailable = |reason| {
            PreviewTimelineWorkPoll::Finished(PreviewTimelineResolution::Unavailable { reason })
        };
        let generation = self.execution.borrow().generation();
        let epoch = snapshot.transport().epoch();
        if !work.is_active() || work.request().generation() != generation {
            return unavailable(PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineEvaluation,
                "prepared Timeline execution lost its original owner",
            ));
        }
        let processor_sources = || {
            work.processor_sources(self.media_source_work_policy(snapshot), |request| {
                self.media_preview_key_for_timeline_request(
                    snapshot,
                    &request,
                    MediaKeyIntent::FrozenRecipe,
                )
            })
        };
        if !work.needs_visual_worker() {
            if work.needs_processor_source_handoff()
                && let Err(reason) = processor_sources()
            {
                return unavailable(reason);
            }
            return PreviewTimelineWorkPoll::Finished(work.execute_inline(&self.scratch));
        }
        let key = work.key();
        let scope = super::super::preview_processor_feedback::PreviewProcessorFeedbackScope {
            key: Some(
                super::super::preview_processor_feedback::PreviewProcessorWorkKey::Visual(key),
            ),
            generation,
            epoch,
        };
        if !snapshot.transport().is_speculative_preparation() {
            self.bind_current_processor_feedback_scope(scope);
        }
        if self
            .visual_failures
            .borrow()
            .get(&key)
            .is_some_and(|failure| failure.native_wait.is_some() && !failure.retry_is_ready())
        {
            self.execution.borrow_mut().set_pending(true);
            return PreviewTimelineWorkPoll::Pending;
        }
        let failure = self.visual_failures.borrow_mut().remove(&key);
        if let Some(failure) = failure.filter(|failure| !failure.retry_is_ready()) {
            let failure_unavailability =
                failure.unavailability(PreviewOutputStage::TimelineComposite);
            if !snapshot.transport().is_speculative_preparation()
                && let Some(receipt) = failure.blocked
            {
                let mut feedback = mondrian_effects::EffectProcessorFeedbackBatch::new();
                if feedback.push((*receipt).clone()).is_ok() {
                    *self.pending_processor_feedback.borrow_mut() = Some(
                        super::super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                            scope,
                            feedback,
                        },
                    );
                }
            }
            return unavailable(failure_unavailability);
        }
        let ready = self.visual_ready.borrow_mut().remove(&key);
        if let Some(ready) = ready {
            self.complete_editor_refresh(scope);
            if ready.generation() != generation
                || ready.epoch() != epoch
                || !ready.feedback_observation_is_active()
            {
                return unavailable(PreviewUnavailability::stopped(
                    PreviewOutputStage::TimelineComposite,
                    "prepared Timeline completion is stale",
                ));
            }
            return match ready.into_prepared_timeline() {
                Ok((output, feedback, lease)) => {
                    if lease.finalize_preparation() {
                        if !snapshot.transport().is_speculative_preparation()
                            && !feedback.is_empty()
                        {
                            self.completed_preparation_feedback.borrow_mut().replace(Box::new(
                                super::super::preview_processor_feedback::PreviewProcessorFeedbackUpdate {
                                    scope,
                                    feedback,
                                },
                            ));
                        }
                        PreviewTimelineWorkPoll::Finished(output)
                    } else {
                        unavailable(PreviewUnavailability::stopped(
                            PreviewOutputStage::TimelineComposite,
                            "prepared Timeline completion missed its original binding or deadline",
                        ))
                    }
                }
                Err(_) => unavailable(PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineComposite,
                    "prepared Timeline received a foreign visual completion",
                )),
            };
        }
        let Some(task) = self
            .visual_execution
            .as_ref()
            .filter(|_| !self.visual_execution_health_failed.get())
        else {
            return unavailable(PreviewUnavailability::failed(
                PreviewOutputStage::TimelineComposite,
                "Preview visual execution worker is unavailable",
            ));
        };
        let transport = snapshot.transport();
        let ordered_successor =
            transport.is_successor_preparation() && work.ordered_media_assets().is_some();
        let now = Instant::now();
        if ordered_successor && transport.priming_work_deadline().is_some_and(|at| now >= at) {
            return unavailable(PreviewUnavailability::stopped(
                PreviewOutputStage::TimelineComposite,
                "ordered successor missed its original Priming work deadline",
            ));
        }
        work.bind_cancellation(task.cancellation_handle(key));
        if work.ordered_media_assets().is_some() && task.has_pending_key(&key) {
            // A successor that becomes current shares the original CPU
            // attempt and its one working-frame reservation. Its current
            // presentation ticket is obtained separately after preparation.
            self.execution.borrow_mut().set_pending(true);
            return PreviewTimelineWorkPoll::Pending;
        }
        if let Err(reason) = work.freeze_sparse_sources(|assets| {
            self.capture_range_preview_sources(snapshot, assets, None)
        }) {
            return unavailable(reason);
        }
        let ordered_sources = match work
            .ordered_media_assets()
            .map(|assets| {
                self.capture_range_preview_sources(
                    snapshot,
                    assets,
                    Some(work.request().frame_extent()),
                )
            })
            .transpose()
        {
            Ok(sources) => sources,
            Err(reason) => return unavailable(reason),
        };
        let sources = match if ordered_sources.is_some() {
            Ok(crate::app::preview_processor_sources::PreviewProcessorSourceWork::from_node_bindings(
                self.media_source_work_policy(snapshot), [],
            ))
        } else {
            processor_sources()
        } {
            Ok(sources) => sources,
            Err(reason) => return unavailable(reason),
        };
        let intent = media_preview_viewer_access_intent(
            snapshot.transport().is_playing(),
            snapshot.transport().seek_source(),
        );
        let class = media_preview_frame_work_class(media_preview_access_mode_for_intent(intent));
        let demand = snapshot
            .transport()
            .is_playing()
            .then(|| snapshot.transport().demand())
            .flatten();
        let sampled_at = Instant::now();
        let adapter_deadline = if ordered_successor {
            transport.priming_work_deadline()
        } else {
            demand.and_then(|demand| demand.adapter_deadline())
        };
        let deadline = match (adapter_deadline, work.request().cancellation().deadline()) {
            (Some(owner), Some(prepared)) => Some(owner.min(prepared)),
            (owner, prepared) => owner.or(prepared),
        }
        .map(|deadline| task.project_adapter_deadline(deadline, sampled_at));
        let grant = self.heterogeneous_effect_decision.get().cpu_prefix_grant();
        if let Err(reason) = work.admit_auxiliary_working_set(&mut self.frame_store.borrow_mut()) {
            return unavailable(reason);
        }
        if !self.viewer_cpu_fallback_active.get() {
            work.admit_temporal_gpu_inputs(&mut self.frame_store.borrow_mut());
        }
        let sequence_id = work.sequence_id();
        let native_gui =
            if ordered_sources.is_some() || work.materializes_interactive_approximation() {
                None
            } else {
                self.native_visual_gui_work(snapshot, sequence_id, scope)
            };
        let refresh = native_gui.as_ref().is_some_and(|work| work.carries_editor_refresh());
        let payload = VisualExecutionTaskPayload::prepared_timeline(
            epoch,
            work,
            grant.effect_session(),
            self.scratch.borrow().cpu_working_set_diagnostics().grant,
        )
        .with_processor_sources(sources)
        .with_ordered_sources(ordered_sources)
        .with_viewer_edit_confirmation(self.viewer_edit_confirmation_for(
            snapshot,
            super::super::preview_viewer_overlay::ViewerOverlayWorker::VisualExecution,
        ))
        .with_native_gui_work(native_gui);
        let submission = task.submit(VisualExecutionAdmission::new(
            key,
            generation,
            if snapshot.transport().is_speculative_preparation() {
                mondrian_playback::FrameWorkPriority::Prefetch
            } else {
                mondrian_playback::FrameWorkPriority::Current
            },
            class,
            demand.map(|demand| demand.identity()),
            deadline,
            payload,
        ));
        if refresh
            && matches!(
                submission,
                mondrian_playback::FrameWorkSubmission::Queued { .. }
                    | mondrian_playback::FrameWorkSubmission::UpdatedQueued { .. }
            )
        {
            self.pending_native_visual_gui_refresh.set(None);
            self.admit_editor_refresh(scope, snapshot);
        }
        match submission {
            mondrian_playback::FrameWorkSubmission::Queued { .. }
            | mondrian_playback::FrameWorkSubmission::UpdatedQueued { .. }
            | mondrian_playback::FrameWorkSubmission::ReusedInFlight
            | mondrian_playback::FrameWorkSubmission::DroppedBackpressure => {
                self.execution.borrow_mut().set_pending(true);
                PreviewTimelineWorkPoll::Pending
            }
            mondrian_playback::FrameWorkSubmission::DroppedObsoleteGeneration => {
                unavailable(PreviewUnavailability::stopped(
                    PreviewOutputStage::TimelineComposite,
                    "prepared Timeline generation is obsolete",
                ))
            }
            mondrian_playback::FrameWorkSubmission::DroppedInvalidClass
            | mondrian_playback::FrameWorkSubmission::Closed => {
                unavailable(PreviewUnavailability::failed(
                    PreviewOutputStage::TimelineComposite,
                    "Preview visual Broker rejected prepared Timeline work",
                ))
            }
        }
    }

    fn record_timeline_execution_fact(&self, fact: &PreviewTimelineExecutionFact) {
        match fact {
            PreviewTimelineExecutionFact::Composite(diagnostics) => {
                self.record_composite(*diagnostics);
            }
            PreviewTimelineExecutionFact::ColorTransform(diagnostics) => {
                self.record_color_transform(*diagnostics);
            }
            PreviewTimelineExecutionFact::ColorStage(diagnostics) => {
                self.record_color_stage(*diagnostics);
            }
            PreviewTimelineExecutionFact::CpuExecution(durations) => {
                let total_us =
                    durations.working_prepare_us.saturating_add(durations.cpu_composite_us);
                self.record_render_stage_durations(
                    total_us,
                    PreviewRenderStageDurations::from_cpu_execution(*durations),
                );
            }
        }
    }
}
