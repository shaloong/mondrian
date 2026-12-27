//! UI-independent final Preview output arbitration.
//!
//! Timeline evaluation and media adaptation produce a resolved plan. This deep
//! Module alone decides whether that plan uses an exact registered GPU output,
//! a raster cache entry, an explicitly scoped stale output, or the CPU output
//! boundary. Window and Headless Adapters only project the returned state.

use super::*;
use sha2::Digest;

impl<O: Clone> PreviewProductionRuntime<O> {
    /// Arbitrate the exact output for the Adapter's physical carrier. A GPU
    /// carrier admits raster publication only after explicit CPU fallback.
    pub(crate) fn presentation(
        &self,
        request: PreviewFrameExecutionRequest<'_>,
        carrier: PreviewPresentationCarrier,
    ) -> PreviewPresentationState<O> {
        if self.media_retry_pending.replace(false) {
            bump(&self.media_retry_acknowledgements);
        }
        let snapshot = request.snapshot();
        let proxy_demands = request.proxy_demands();
        let transport = snapshot.transport();
        let running_without_demand = transport.is_playing() && transport.demand().is_none();
        let raster_admitted = carrier == PreviewPresentationCarrier::CpuRaster
            || self.viewer_cpu_fallback_active.get();
        bump(&self.metrics.render_requests);
        self.synchronize_visual_program_authoring_session(snapshot);
        self.synchronize_transport_intent(transport.intent());
        self.execution.borrow_mut().set_pending(false);
        self.last_color_rejection.replace(None);
        let Some(authoring) = snapshot.authoring() else {
            self.invalidate_preview_generation();
            self.scheduler.prune_obsolete();
            return self.observe_preview_state(PreviewPresentationState::Unavailable(
                PreviewUnavailability::no_content(
                    PreviewOutputStage::Project,
                    "no active Sequence",
                ),
            ));
        };
        let Some(sequence) = authoring.active_sequence() else {
            self.invalidate_preview_generation();
            self.scheduler.prune_obsolete();
            return self.observe_preview_state(PreviewPresentationState::Unavailable(
                PreviewUnavailability::no_content(
                    PreviewOutputStage::Project,
                    "no active Sequence",
                ),
            ));
        };
        if self.viewer_cpu_fallback_active.get()
            && let Some(reason) = self.viewer_cpu_fallback_display_unavailability(snapshot)
        {
            self.scheduler.prune_obsolete();
            return self.observe_preview_state(PreviewPresentationState::Unavailable(reason));
        }
        let frame = transport.current_frame().max(0);
        let (width, height) =
            preview_dimensions_for_snapshot(snapshot, sequence, self.raster_requirement.get());
        let display_snapshot = self.display_snapshot.borrow();
        let display_color_space = match preview_display_color_space(
            sequence,
            authoring.color_environment().engine(),
            snapshot.viewer_display(),
            display_snapshot.as_ref(),
        ) {
            Ok(color_space) => color_space,
            Err(blocker) => {
                self.record_preview_gpu_output_blocker(&blocker);
                self.scheduler.prune_obsolete();
                return self.observe_preview_state(PreviewPresentationState::Unavailable(
                    PreviewUnavailability::blocked(
                        PreviewOutputStage::DisplayContract,
                        blocker.description(),
                    ),
                ));
            }
        };
        let color_context =
            match sequence.settings.root_program_color_context(authoring.color_environment()) {
                Ok(context) => context,
                Err(error) => {
                    self.scheduler.prune_obsolete();
                    return self.observe_preview_state(PreviewPresentationState::Unavailable(
                        PreviewUnavailability::blocked(
                            PreviewOutputStage::ProgramOutput,
                            format!("invalid Program color context: {error}"),
                        ),
                    ));
                }
            };
        let generation_binding =
            self.activate_preview_generation(ViewerPreviewGenerationKey::from_snapshot(
                snapshot,
                sequence,
                frame,
                width,
                height,
                display_color_space,
                self.display_snapshot_identity.get(),
                self.raster_requirement.get(),
            ));
        if carrier == PreviewPresentationCarrier::ExternalGpu
            && !transport.is_playing()
            && matches!(generation_binding, PreviewGenerationBinding::Current(_))
            && let Some((key, output)) = self.registered_exact_current_gpu_output_artifact()
            && (!key.requires_auxiliary_revalidation
                || color_context
                    .output_color_space()
                    .color()
                    .and_then(|program_output| {
                        RenderMonitorAdaptation::new(
                            program_output,
                            display_color_space,
                            color_context.engine().clone(),
                        )
                        .ok()
                    })
                    .is_some_and(|adaptation| {
                        self.can_reuse_auxiliary_gpu_output(snapshot, &key, &adaptation)
                    }))
        {
            // The Window already owns the final output for this exact still
            // generation. Resolving its retired decoder inputs again would
            // start a new media request on every UI projection.
            self.try_release_settled_transport_media_residency();
            return self.observe_preview_state(PreviewPresentationState::Ready(
                PreviewPresentationCandidate::new(
                    PreviewPresentationContent::Gpu(output),
                    self.playback_presentation_ticket(snapshot),
                ),
            ));
        }
        let render_started_at = Instant::now();
        let resolve_started_at = Instant::now();
        let evaluation_key = FrameEvaluationKey {
            sequence_id: sequence.id,
            sequence_revision: sequence.revision,
            author_generation: snapshot
                .authoring()
                .map(PreviewAuthoringSnapshot::author_generation)
                .unwrap_or(0),
            frame,
            width,
            height,
            runtime_scale: self.execution_scale(snapshot),
            raster_requirement: self.raster_requirement.get(),
            display_color_space,
            display_contract_identity: self.display_snapshot_identity.get(),
        };
        let resolved = self.acquire_frame_evaluation(
            snapshot,
            proxy_demands,
            sequence,
            frame,
            width,
            height,
            color_context,
            evaluation_key,
        );
        let mut render_stage_durations = PreviewRenderStageDurations {
            resolve_us: app_duration_us(resolve_started_at.elapsed()),
            ..PreviewRenderStageDurations::default()
        };
        let preview_state = match resolved {
            FrameResolutionOutcome::Ready(evaluation) => {
                let transient_cpu_fallback = self.viewer_cpu_fallback_active.get()
                    && !matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable);
                if raster_admitted
                    && (evaluation.approximation.is_interactive() || transient_cpu_fallback)
                {
                    return self.present_transient_raster(snapshot, &evaluation, sequence);
                }
                let base_output_key =
                    if matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable) {
                        evaluation.output_key.clone()
                    } else {
                        // An Uncacheable graph may keep one in-progress attempt
                        // stable across UI polls, but it must never rebound work
                        // across Preview generations merely because its semantic
                        // graph fingerprint is unchanged.
                        let execution_nonce = self.execution.borrow_mut().issue_candidate_id();
                        evaluation.output_key.with_execution_nonce(execution_nonce)
                    };
                let (monitoring_tap, monitoring_settings) = self.viewer_signal_monitoring.get();
                let output_key =
                    base_output_key.with_signal_monitoring(monitoring_tap, monitoring_settings);
                self.execution
                    .borrow_mut()
                    .set_presentation_quality(evaluation.presentation_quality());
                let final_cache_lookup_started_at = Instant::now();
                // GPU outputs include monitor adaptation; raster cache identity
                // remains display-independent because CPU packaging already
                // records its concrete presentation color space.
                let external_cache_key =
                    matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable)
                        .then(|| {
                            evaluation.color_context.output_color_space().color().and_then(
                                |program_output_color_space| {
                                    RenderMonitorAdaptation::new(
                                        program_output_color_space,
                                        display_color_space,
                                        evaluation.color_context.engine().clone(),
                                    )
                                    .ok()
                                    .map(|adaptation| {
                                        base_output_key
                                            .with_monitor_adaptation(&adaptation)
                                            .with_signal_monitoring(
                                                monitoring_tap,
                                                monitoring_settings,
                                            )
                                    })
                                },
                            )
                        })
                        .flatten();
                if let Some(frame) = external_cache_key
                    .as_ref()
                    .and_then(|cache_key| self.registered_gpu_output_for_key(cache_key))
                {
                    self.try_release_settled_transport_media_residency();
                    render_stage_durations.final_cache_lookup_us =
                        app_duration_us(final_cache_lookup_started_at.elapsed());
                    self.record_render_stage_durations(
                        app_duration_us(render_started_at.elapsed()),
                        render_stage_durations,
                    );
                    PreviewPresentationState::Ready(PreviewPresentationCandidate::new(
                        PreviewPresentationContent::Gpu(frame),
                        self.playback_presentation_ticket(snapshot),
                    ))
                } else if let Some(frame) = (raster_admitted
                    && matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable))
                .then(|| self.cached_viewer_frame(&output_key))
                .flatten()
                {
                    render_stage_durations.final_cache_lookup_us =
                        app_duration_us(final_cache_lookup_started_at.elapsed());
                    self.record_render_stage_durations(
                        app_duration_us(render_started_at.elapsed()),
                        render_stage_durations,
                    );
                    if running_without_demand {
                        self.stale_viewer_content_for_sequence(sequence, width, height)
                            .map(PreviewPresentationState::Stale)
                            .unwrap_or(PreviewPresentationState::Loading)
                    } else {
                        self.frame_store.borrow_mut().pin_viewer_frame(ScopedPreviewRasterFrame {
                            sequence_id: sequence.id,
                            width,
                            height,
                            frame: frame.clone(),
                        });
                        PreviewPresentationState::Ready(PreviewPresentationCandidate::new(
                            PreviewPresentationContent::Raster(frame),
                            self.playback_presentation_ticket(snapshot),
                        ))
                    }
                } else if !raster_admitted
                    || transport.is_playing()
                    || self.viewer_cpu_fallback_active.get()
                {
                    // An external GPU Adapter owns the presentation ticket even
                    // while paused. A raster cache hit or inline CPU composite
                    // must not consume it before that owner submits its output.
                    // Playback presentation is a read/projection seam on the
                    // UI thread. A cache miss must be executed by the GPU
                    // candidate path (or a future bounded fallback worker),
                    // never by an inline full-frame CPU composite. This rule
                    // applies equally to media and generated-only plans:
                    // source kind cannot become UI scheduling authority.
                    render_stage_durations.final_cache_lookup_us =
                        app_duration_us(final_cache_lookup_started_at.elapsed());
                    self.record_render_stage_durations(
                        app_duration_us(render_started_at.elapsed()),
                        render_stage_durations,
                    );
                    self.stale_viewer_content_for_sequence(sequence, width, height)
                        .map(PreviewPresentationState::Stale)
                        .unwrap_or(PreviewPresentationState::Loading)
                } else {
                    render_stage_durations.final_cache_lookup_us =
                        app_duration_us(final_cache_lookup_started_at.elapsed());
                    let raster_contract =
                        match preview_raster_presentation_contract(&evaluation.color_context) {
                            Ok(contract) => contract,
                            Err(error) => {
                                return self.observe_preview_state(
                                    PreviewPresentationState::Unavailable(error.unavailability()),
                                );
                            }
                        };
                    let cached_working =
                        evaluation.working.as_ref().map(|owned| (**owned).clone()).or_else(|| {
                            evaluation.render_cache_identity.and_then(|identity| {
                                self.timeline_render_cache.borrow().ready_frame(identity)
                            })
                        });
                    if let Err(error) = self.scratch.borrow().admit_cpu_active_working_set(
                        evaluation.cpu_materialization_active_bytes,
                        mondrian_renderer::TimelineCpuCompositePrecision::Float32,
                    ) {
                        return self.observe_preview_state(PreviewPresentationState::Unavailable(
                            PreviewUnavailability::blocked(
                                PreviewOutputStage::TimelineComposite,
                                error.to_string(),
                            ),
                        ));
                    }
                    let render_cache_hit = cached_working.is_some();
                    let _auxiliary_work_reservation = if cached_working.is_none() {
                        let required =
                            match crate::app::preview_auxiliary::resolved_auxiliary_working_bytes(
                                &evaluation.elements,
                            ) {
                                Ok(required) => required,
                                Err(error) => {
                                    return self.observe_preview_state(
                                        PreviewPresentationState::Unavailable(
                                            error.unavailability(),
                                        ),
                                    )
                                }
                            };
                        match crate::app::preview_auxiliary::reserve_auxiliary_working_set(
                            &mut self.frame_store.borrow_mut(),
                            required,
                        ) {
                            Ok(reservation) => reservation,
                            Err(reason) => {
                                return self.observe_preview_state(
                                    PreviewPresentationState::Unavailable(reason),
                                )
                            }
                        }
                    } else {
                        None
                    };
                    let cancellation = self.execution.borrow().generation_cancellation();
                    let mut checkpoint = || {
                        cancellation
                            .is_canceled()
                            .then_some(mondrian_effects::EffectProcessorStopReason::Canceled)
                    };
                    let mut control =
                        mondrian_effects::EffectProcessorControl::new(&mut checkpoint);
                    let execution = match cached_working {
                        Some(frame) => present_preview_working_with_signal_monitoring(
                            PreviewWorkingCompositeOutput {
                                frame,
                                composite_diagnostics: TimelineCompositeDiagnostics::default(),
                                input_color_diagnostics: Vec::new(),
                                input_color_stage_diagnostics: RenderColorStageDiagnostics::default(
                                ),
                                execution_durations: PreviewCpuExecutionDurations::default(),
                            },
                            &evaluation.color_context,
                            monitoring_tap,
                            monitoring_settings,
                            &mut self.scratch.borrow_mut(),
                        ),
                        None => composite_resolved_preview_with_signal_monitoring(
                            width,
                            height,
                            &evaluation.elements,
                            &evaluation.color_context,
                            evaluation.sampling,
                            monitoring_tap,
                            monitoring_settings,
                            &mut self.scratch.borrow_mut(),
                            &mut control,
                        ),
                    };
                    let execution = control.checkpoint().map_err(|reason| {
                        super::super::preview_cpu_execution::PreviewCpuExecutionError::TimelineComposite(
                            mondrian_renderer::TimelineCompositeError::FloatEffect {
                                reason: mondrian_effects::EffectFloatExecutionError::Stopped { reason },
                            },
                        )
                    }).and(execution);
                    let output = match execution {
                        Ok(rgba) => rgba,
                        Err(err) => {
                            let reason = err.unavailability();
                            tracing::warn!(
                                code = reason.code(),
                                detail = reason.detail(),
                                "viewer Preview CPU execution failed"
                            );
                            return self.observe_preview_state(
                                PreviewPresentationState::Unavailable(reason),
                            );
                        }
                    };
                    let presentation_fingerprint =
                        sha2::Sha256::digest(format!("{}", output_key).as_bytes()).into();
                    match crate::app::gallery_authoring::gallery_capture_payload_from_preview(
                        "Still",
                        presentation_fingerprint,
                        &output,
                    ) {
                        Ok(payload) => {
                            self.last_gallery_capture.borrow_mut().replace(payload);
                        }
                        Err(error) => tracing::warn!(
                            %error,
                            "latest CPU Viewer output could not become a Gallery capture"
                        ),
                    }
                    render_stage_durations.accumulate_cpu_execution(output.execution_durations);
                    self.record_cpu_execution_evidence(&output);
                    self.record_composite(output.composite_diagnostics);
                    self.record_color_transform(output.color_diagnostics);
                    if let Some(diagnostics) = output.monitor_color_diagnostics {
                        self.record_color_transform(diagnostics);
                    }
                    self.record_color_stage(output.color_stage_diagnostics);
                    if !render_cache_hit && let Some(identity) = evaluation.render_cache_identity {
                        match mondrian_render_cache::TimelineRenderCacheFrame::new(
                            identity,
                            output.working_frame.into_rgba_f32(),
                        ) {
                            Ok(frame) => self.timeline_render_cache.borrow_mut().publish(frame),
                            Err(error) => tracing::warn!(
                                %identity,
                                %error,
                                "rejected invalid Timeline render-cache publication"
                            ),
                        }
                    }
                    let frame_packaging_started_at = Instant::now();
                    let key = preview_raster_resource_key(&output_key);
                    match PreviewRasterFrame::new(
                        key,
                        width,
                        height,
                        raster_contract.color_space,
                        output.rgba,
                    ) {
                        Ok(frame) => {
                            if matches!(evaluation.reuse_policy, EvaluationReusePolicy::Reusable) {
                                self.frame_store
                                    .borrow_mut()
                                    .insert_viewer_frame(output_key.clone(), frame.clone());
                            }
                            render_stage_durations.frame_packaging_us =
                                app_duration_us(frame_packaging_started_at.elapsed());
                            self.record_render_stage_durations(
                                app_duration_us(render_started_at.elapsed()),
                                render_stage_durations,
                            );
                            self.frame_store.borrow_mut().pin_viewer_frame(
                                ScopedPreviewRasterFrame {
                                    sequence_id: sequence.id,
                                    width,
                                    height,
                                    frame: frame.clone(),
                                },
                            );
                            PreviewPresentationState::Ready(PreviewPresentationCandidate::new(
                                PreviewPresentationContent::Raster(frame),
                                self.playback_presentation_ticket(snapshot),
                            ))
                        }
                        Err(error) => {
                            PreviewPresentationState::Unavailable(PreviewUnavailability::failed(
                                PreviewOutputStage::FramePackaging,
                                error.to_string(),
                            ))
                        }
                    }
                }
            }
            FrameResolutionOutcome::Pending(_) => self
                .stale_viewer_content_for_sequence(sequence, width, height)
                .map(PreviewPresentationState::Stale)
                .unwrap_or(PreviewPresentationState::Loading),
            FrameResolutionOutcome::Empty => {
                self.execution
                    .borrow_mut()
                    .set_presentation_quality(mondrian_playback::FramePresentationQuality::Ready);
                if running_without_demand {
                    self.stale_viewer_content_for_sequence(sequence, width, height)
                        .map(PreviewPresentationState::Stale)
                        .unwrap_or(PreviewPresentationState::Loading)
                } else {
                    PreviewPresentationState::Transparent(PreviewPresentationCandidate::new(
                        (),
                        self.playback_presentation_ticket(snapshot),
                    ))
                }
            }
            FrameResolutionOutcome::Unavailable(reason) => {
                PreviewPresentationState::Unavailable(reason)
            }
        };
        self.schedule_media_prefetches(snapshot, proxy_demands, sequence, frame, width, height);
        self.scheduler.prune_obsolete();
        if matches!(&preview_state, PreviewPresentationState::Loading) {
            self.publish_media_retry_if_actionable();
        }
        self.observe_preview_state(preview_state)
    }

    fn present_transient_raster(
        &self,
        snapshot: &PreviewExecutionSnapshot<'_>,
        evaluation: &ResolvedFrameEvaluation,
        sequence: &Sequence,
    ) -> PreviewPresentationState<O> {
        let (tap, settings) = self.viewer_signal_monitoring.get();
        let key = evaluation.output_key.with_signal_monitoring(tap, settings);
        let generation = self.execution.borrow().generation();
        let intent = snapshot.transport().playback_intent();
        let completion = self.cpu_fallback_in_flight.borrow().as_ref().and_then(|pending| {
            (pending.completion.is_some()
                && pending.attempt.generation == generation
                && pending.attempt.epoch == snapshot.transport().epoch()
                && pending.attempt.intent == intent
                && pending.attempt.target == PreviewCpuOutputTarget::Raster
                && pending.attempt.semantic_key == key)
                .then(|| pending.attempt.output_key.clone())
        });
        let (width, height) = (evaluation.key.width, evaluation.key.height);
        if let Some(key) = completion {
            if let Some(frame) = self.frame_store.borrow_mut().viewer_frame(&key) {
                self.execution
                    .borrow_mut()
                    .set_presentation_quality(evaluation.presentation_quality());
                return self.observe_preview_state(PreviewPresentationState::Ready(
                    PreviewPresentationCandidate::new(
                        PreviewPresentationContent::Raster(frame),
                        self.playback_presentation_ticket(snapshot),
                    ),
                ));
            }
            // Frame Store pressure may evict the raster before presentation.
            self.retire_cpu_fallback_pending();
        }
        let plan = ResolvedPlanView::from_evaluation(evaluation, key.clone(), key, false);
        let state = match self.schedule_cpu_fallback(
            snapshot,
            &plan,
            width,
            height,
            false,
            PreviewCpuOutputTarget::Raster,
        ) {
            PreviewGpuFrameState::Unavailable(reason) => {
                PreviewPresentationState::Unavailable(reason)
            }
            _ => self
                .stale_viewer_content_for_sequence(sequence, width, height)
                .map(PreviewPresentationState::Stale)
                .unwrap_or(PreviewPresentationState::Loading),
        };
        self.observe_preview_state(state)
    }

    fn cached_viewer_frame(&self, key: &ViewerPreviewCacheKey) -> Option<PreviewRasterFrame> {
        let frame = self.frame_store.borrow_mut().viewer_frame(key);
        if frame.is_some() {
            bump(&self.metrics.viewer_frame_cache_hits);
        } else {
            bump(&self.metrics.viewer_frame_cache_misses);
        }
        frame
    }

    pub(super) fn stale_viewer_content_for_sequence(
        &self,
        sequence: &Sequence,
        width: u32,
        height: u32,
    ) -> Option<PreviewPresentationContent<O>> {
        self.execution
            .borrow()
            .current_output()
            .filter(|(key, _)| key.sequence_id == sequence.id)
            .map(|(_, output)| PreviewPresentationContent::Gpu(output.clone()))
            .or_else(|| {
                self.stale_frame_for_sequence(sequence, width, height)
                    .map(PreviewPresentationContent::Raster)
            })
    }

    fn observe_preview_state(
        &self,
        state: PreviewPresentationState<O>,
    ) -> PreviewPresentationState<O> {
        if matches!(
            state,
            PreviewPresentationState::Transparent(_) | PreviewPresentationState::Unavailable(_)
        ) {
            self.clear_terminal_viewer_state();
        }
        self.record_preview_state(&state);
        state
    }

    fn record_preview_state(&self, state: &PreviewPresentationState<O>) {
        match state {
            PreviewPresentationState::Ready(_) => bump(&self.metrics.ready_frames),
            PreviewPresentationState::Transparent(_) => bump(&self.metrics.ready_frames),
            PreviewPresentationState::Loading => bump(&self.metrics.loading_frames),
            PreviewPresentationState::Stale(_) => bump(&self.metrics.stale_frames),
            PreviewPresentationState::Unavailable(reason) => {
                bump(&self.metrics.unavailable_frames);
                self.unavailability_evidence.borrow_mut().observe(reason);
            }
        }
    }
}
