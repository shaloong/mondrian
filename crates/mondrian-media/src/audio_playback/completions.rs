use super::*;

impl AudioPlayback {
    /// Returns false on disconnect. Never admit more output after losing the worker.
    pub(super) fn drain_render_completions(
        &mut self,
        plan: &mut AudioPlaybackPollPlan,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<bool, AudioPlaybackError> {
        loop {
            let completion = match self.completion_rx.try_recv() {
                Ok(completion) => completion,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.mark_render_execution_unavailable() {
                        events.push(AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly {
                            reason: "render completion channel disconnected".to_owned(),
                        });
                    }
                    return Ok(false);
                }
            };
            let completion = match completion {
                RenderCompletion::Pcm(completion) => completion,
                RenderCompletion::NativeReprepare(completion) => {
                    self.accept_native_reprepare_completion(completion, events);
                    continue;
                }
                RenderCompletion::NativeAuthorTerminalBatch(completion) => {
                    self.accept_terminal_author_completion(completion, events);
                    continue;
                }
                RenderCompletion::NativeAuthorHandoff(completion) => {
                    self.accept_native_author_handoff_completion(*completion, events);
                    continue;
                }
                RenderCompletion::NativeParameterQuery(completion) => {
                    let NativeParameterQueryCompletion {
                        ticket,
                        generation,
                        renderer_id,
                        installed_generation,
                        cancellation,
                        query,
                        mut completion,
                    } = *completion;
                    if !self.native_parameter_query_pending.as_ref().is_some_and(|pending| {
                        (pending.ticket, pending.generation, pending.renderer_id)
                            == (ticket, generation, renderer_id)
                    }) {
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                        continue;
                    }
                    if cancellation.is_canceled() {
                        completion = AudioNativeParameterQueryCompletion::Cancelled;
                    }
                    let current = generation == self.generation
                        && self
                            .renderer
                            .as_ref()
                            .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self
                            .owner_installation
                            .current_claim()?
                            .is_some_and(|claim| claim.generation() == installed_generation)
                        && self.native_editor_attachment == Some((renderer_id, query.target));
                    self.native_parameter_query_pending = None;
                    if !current {
                        completion = AudioNativeParameterQueryCompletion::Cancelled;
                    }
                    events.push(AudioPlaybackEvent::NativeParameterQueryCompleted {
                        ticket,
                        renderer_id,
                        generation,
                        query,
                        completion,
                    });
                    continue;
                }
                RenderCompletion::NativeEditor(completion) => {
                    self.accept_editor_completion(*completion, plan, events)?;
                    continue;
                }
                RenderCompletion::NativeObservations {
                    generation,
                    renderer_id,
                    installation_generation,
                    result,
                } => {
                    let result = match result {
                        NativeObservationCompletion::SourceClosed(result) => {
                            self.accept_source_close_completion(
                                generation,
                                renderer_id,
                                installation_generation,
                                result,
                            );
                            continue;
                        }
                        result => result,
                    };
                    if self.native_diagnostic_in_flight == Some((generation, renderer_id)) {
                        self.native_diagnostic_in_flight = None;
                    }
                    if generation == self.generation
                        && self
                            .renderer
                            .as_ref()
                            .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self.owner_installation.current_claim().is_ok_and(|claim| {
                            claim.map(|claim| claim.generation()) == installation_generation
                        })
                    {
                        match result {
                            NativeObservationCompletion::Observed(Some(batch))
                                if !batch.is_empty_complete() =>
                            {
                                let batch = *batch;
                                if let Some(diagnostics) = batch.diagnostics
                                    && !diagnostics.is_empty_complete()
                                {
                                    events.push(AudioPlaybackEvent::NativeDiagnosticsObserved {
                                        renderer_id,
                                        generation,
                                        batch: Box::new(diagnostics),
                                    });
                                }
                                // Refresh actual view target before parameter/proposal
                                // admission on this same renderer/claim completion.
                                if let Some(observation) = batch.attachment {
                                    if !observation.retained
                                        && self.native_editor_attachment
                                            == Some((renderer_id, observation.previous))
                                    {
                                        self.native_editor_attachment = None;
                                    }
                                    events.push(
                                        AudioPlaybackEvent::NativeEditorAttachmentObserved {
                                            renderer_id,
                                            generation,
                                            observation: Box::new(observation),
                                        },
                                    );
                                }
                                if let Some(observation) = batch.parameters {
                                    events.push(
                                        AudioPlaybackEvent::NativeParameterObservationsObserved {
                                            renderer_id,
                                            generation,
                                            observation: Box::new(observation),
                                        },
                                    );
                                }
                                if let Some(proposal) = batch.author {
                                    events.push(AudioPlaybackEvent::NativeAuthorProposalObserved {
                                        renderer_id,
                                        generation,
                                        proposal: Box::new(proposal),
                                    });
                                }
                            }
                            NativeObservationCompletion::SourceClosed(result) => {
                                self.retire_source_close_result(result)
                            }
                            NativeObservationCompletion::Observed(_) => {}
                            NativeObservationCompletion::PortNames { locator, observation } => {
                                if let Some(source) = self.native_port_names_source() {
                                    let observation = observation.filter(|observed| {
                                        observed.target.installed_generation
                                            == source.installation_generation
                                            && locator.matches_target(observed.target)
                                    });
                                    events.push(AudioPlaybackEvent::NativePortNamesObserved {
                                        source,
                                        locator,
                                        observation,
                                    });
                                }
                            }
                            NativeObservationCompletion::Refused(reason) => {
                                events.push(AudioPlaybackEvent::NativeObservationPollRefused {
                                    renderer_id,
                                    generation,
                                    reason,
                                })
                            }
                        }
                    } else {
                        if let NativeObservationCompletion::Observed(Some(batch)) = result {
                            self.native_diagnostic_discarded_records = self
                                .native_diagnostic_discarded_records
                                .saturating_add(batch.diagnostic_record_count() as u64);
                        }
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                    }
                    continue;
                }
                RenderCompletion::NativeOwnerBindings {
                    generation,
                    renderer_id,
                    installation_generation,
                    status,
                } => {
                    // Binding belongs to the installed Source, independently
                    // of a PCM-only suspension/generation retirement.
                    if self
                        .renderer
                        .as_ref()
                        .is_some_and(|renderer| renderer.materialization_id == renderer_id)
                        && self.owner_installation.current_claim().is_ok_and(|claim| {
                            claim.is_some_and(|claim| claim.generation() == installation_generation)
                        })
                    {
                        self.native_owner_binding_status = Some(status);
                        events.push(AudioPlaybackEvent::NativeOwnerBindingsObserved {
                            renderer_id,
                            generation,
                            status,
                        });
                    } else {
                        self.stale_completion_count = self.stale_completion_count.saturating_add(1);
                    }
                    continue;
                }
            };
            self.accept_pcm_completion(completion, plan, events)?;
        }
        Ok(true)
    }

    fn accept_editor_completion(
        &mut self,
        completion: NativeEditorCompletion,
        plan: &mut AudioPlaybackPollPlan,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<(), AudioPlaybackError> {
        let NativeEditorCompletion { renderer_id, cancellation, claim, intent, outcome } =
            completion;
        let current_claim = self.owner_installation.current_claim()?;
        let current_install = current_claim
            .as_ref()
            .is_some_and(|current| current.generation() == claim.generation());
        // A completed SDK effect still owns its exact view receipt
        // across reinstallation of the same Runtime. Current binding
        // checks still govern parameter and author operations.
        let retained_effect =
            !matches!(
                outcome,
                mondrian_core::NativeAudioEditorControlOutcome::Refused(_)
            ) && current_claim.as_ref().is_some_and(|current| current.same_registration(&claim));
        let same_renderer = self
            .renderer
            .as_ref()
            .is_some_and(|renderer| renderer.materialization_id == renderer_id);
        let retained_close = matches!(
            intent,
            mondrian_core::NativeAudioEditorControlIntent::Close { .. }
        );
        if same_renderer
            && (((current_install || retained_close) && !cancellation.is_canceled())
                || retained_effect)
        {
            match &outcome {
                mondrian_core::NativeAudioEditorControlOutcome::Opened { target, .. } => {
                    self.native_editor_attachment = Some((renderer_id, *target))
                }
                mondrian_core::NativeAudioEditorControlOutcome::ClosePending { target, .. }
                    if self.native_editor_attachment.is_none_or(|(owner, retained)| {
                        owner == renderer_id
                            && (retained == *target || Some(retained) == intent.expected_target())
                    }) =>
                {
                    self.native_editor_attachment = Some((renderer_id, *target))
                }
                mondrian_core::NativeAudioEditorControlOutcome::Closed { target }
                    if self.native_editor_attachment.is_some_and(|(owner, retained)| {
                        owner == renderer_id
                            && (retained == *target || Some(retained) == intent.expected_target())
                    }) =>
                {
                    self.native_editor_attachment = None;
                }
                mondrian_core::NativeAudioEditorControlOutcome::Closed { .. }
                | mondrian_core::NativeAudioEditorControlOutcome::ClosePending { .. } => {}
                mondrian_core::NativeAudioEditorControlOutcome::Refused(_) => {}
            }
            if let mondrian_core::NativeAudioEditorControlOutcome::ClosePending {
                target,
                stage: mondrian_core::NativeAudioEditorDetachStage::ClearHostFrame,
            } = &outcome
                && self.begin_native_editor_cleanup_hold(
                    *target,
                    plan.authority,
                    plan.authority.sample(),
                    events,
                )?
            {
                plan.restart_admission(self.config.high_watermark_frames);
            }
            if let mondrian_core::NativeAudioEditorControlOutcome::Closed { target } = &outcome {
                if self.native_control_hold
                    == Some(NativeControlHold::EditorCleanupPending(*target))
                {
                    self.native_control_hold =
                        Some(if self.native_control_output_retirement.is_none() {
                            NativeControlHold::EditorCleanupCompletePaused(*target)
                        } else {
                            NativeControlHold::EditorDetachedAwaitingQuiescence(*target)
                        });
                }
                if self.native_control_hold
                    == Some(NativeControlHold::EditorCleanupCompletePaused(*target))
                {
                    events.push(AudioPlaybackEvent::NativeEditorCleanupReadyPaused {
                        pending_generation: self.generation,
                        target: *target,
                    });
                }
            }
            events.push(AudioPlaybackEvent::NativeEditorObserved {
                renderer_id,
                generation: self.generation,
                intent,
                outcome,
            });
        } else {
            self.stale_completion_count = self.stale_completion_count.saturating_add(1);
            // A refusal settles the original intent without
            // transferring attachment or native owner authority.
            if same_renderer
                && matches!(
                    outcome,
                    mondrian_core::NativeAudioEditorControlOutcome::Refused(_)
                )
            {
                events.push(AudioPlaybackEvent::NativeEditorObserved {
                    renderer_id,
                    generation: self.generation,
                    intent,
                    outcome,
                });
            }
        }
        Ok(())
    }

    fn accept_pcm_completion(
        &mut self,
        completion: PcmRenderCompletion,
        plan: &mut AudioPlaybackPollPlan,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<(), AudioPlaybackError> {
        if completion.generation != self.generation
            || self
                .renderer
                .as_ref()
                .is_none_or(|renderer| renderer.materialization_id != completion.renderer_id)
        {
            if self
                .pcm_journal
                .expects_old_completion(completion.renderer_id, completion.generation)
            {
                match completion.result {
                    RenderCompletionResult::DeferredForReprepare(_)
                    | RenderCompletionResult::DeferredForEditorCleanup(_)
                    | RenderCompletionResult::DeferredForNativeAuthor { .. } => {}
                    result => match validate_rendered_buffer(completion.request, result) {
                        Ok(buffer) => {
                            let _ = self.pcm_journal.record(
                                completion.renderer_id,
                                completion.generation,
                                completion.request,
                                buffer,
                            );
                        }
                        Err(_) => self.pcm_journal.invalidate_suffix(),
                    },
                }
                self.pcm_journal.settle_old_completion();
            }
            self.stale_completion_count = self.stale_completion_count.saturating_add(1);
            return Ok(());
        }
        self.in_flight = self.in_flight.saturating_sub(1);
        self.in_flight_frames =
            self.in_flight_frames.saturating_sub(completion.request.frame_count);
        let admission = if let RenderCompletionResult::DeferredForReprepare(notice) =
            &completion.result
        {
            CompletionAdmission::DeferForReprepare(*notice)
        } else if let RenderCompletionResult::DeferredForEditorCleanup(target) = &completion.result
        {
            CompletionAdmission::DeferForEditorCleanup(*target)
        } else if let RenderCompletionResult::DeferredForNativeAuthor { target, entry_pending } =
            &completion.result
        {
            CompletionAdmission::DeferForNativeAuthor {
                target: **target,
                entry_pending: *entry_pending,
            }
        } else if !self.output_generation_ready {
            CompletionAdmission::InvalidateGeneration(
                "current-generation PCM completed before callback quiescence".to_owned(),
            )
        } else {
            match validate_rendered_buffer(completion.request, completion.result) {
                Ok(buffer) => {
                    let enqueued = self.output.enqueue(&buffer);
                    // Keep the actual complete owner even after the queue
                    // copy; only the bounded journal owns this PCM Vec now.
                    let _ = self.pcm_journal.record(
                        completion.renderer_id,
                        completion.generation,
                        completion.request,
                        buffer,
                    );
                    match enqueued {
                        Ok(()) => CompletionAdmission::Accepted,
                        Err(error) => CompletionAdmission::InvalidateGeneration(format!(
                            "device output rejected complete PCM window: {error}"
                        )),
                    }
                }
                Err(reason) if completion.allow_window_silence => {
                    let silence = AudioBuffer::silent(
                        completion.request.sample_rate,
                        completion.request.channel_layout,
                        completion.request.frame_count,
                    );
                    match self.output.enqueue(&silence) {
                        Ok(()) => CompletionAdmission::SubstitutedWithSilence(reason),
                        Err(error) => CompletionAdmission::InvalidateGeneration(format!(
                            "render failed ({reason}); exact-silence output was rejected: {error}"
                        )),
                    }
                }
                Err(reason) => CompletionAdmission::InvalidateGeneration(reason),
            }
        };
        match admission {
            CompletionAdmission::Accepted => {
                if matches!(completion.request.continuity, AudioPcmContinuity::Enter(_)) {
                    self.generation_entry_pending = false;
                }
            }
            CompletionAdmission::SubstitutedWithSilence(reason) => {
                self.render_substitution_count = self.render_substitution_count.saturating_add(1);
                events.push(AudioPlaybackEvent::RenderSubstitutedWithSilence {
                    generation: completion.generation,
                    start_sample: completion.request.output_start_sample(),
                    reason,
                });
            }
            CompletionAdmission::DeferForReprepare(notice) => {
                let final_output = self.output.snapshot();
                let final_media_anchor = self.media_anchor;
                let previous_generation = completion.generation;
                self.reprime_prevalidated(
                    plan.authority,
                    false,
                    self.renderer.clone(),
                    PcmRetirementPolicy::BeginNativeHold,
                )?;
                self.native_control_hold = Some(NativeControlHold::Reprepare {
                    notice,
                    phase: NativeRepreparePhase::WaitingOutput,
                    admission: NativeReprepareAdmission::Unstarted,
                });
                self.native_control_output_retirement = Some(NativeControlOutputRetirement {
                    generation: self.generation,
                    token: self.quiescence_token,
                    stream_generation: final_output.map(|snapshot| snapshot.stream_generation),
                    media_anchor: final_media_anchor,
                    acknowledged: false,
                });
                self.render_blocked = true;
                self.recovery_preroll = false;
                plan.restart_admission(self.config.high_watermark_frames);
                events.push(AudioPlaybackEvent::NativeReprepareRequired {
                    previous_generation,
                    pending_generation: self.generation,
                    start_sample: completion.request.output_start_sample(),
                    restart_anchor: plan.authority,
                    final_output,
                    final_media_anchor,
                    notice,
                });
            }
            CompletionAdmission::DeferForNativeAuthor { target, entry_pending } => {
                if matches!(completion.request.continuity, AudioPcmContinuity::Enter(_)) {
                    self.generation_entry_pending = entry_pending;
                }
                self.begin_native_author_hold(
                    target,
                    Some(completion.request.output_start_sample()),
                );
                events.push(AudioPlaybackEvent::NativeAuthorPending {
                    target,
                    start_sample: completion.request.output_start_sample(),
                    generation: self.generation,
                });
            }
            CompletionAdmission::DeferForEditorCleanup(target) => {
                if self.begin_native_editor_cleanup_hold(
                    target,
                    plan.authority,
                    completion.request.output_start_sample(),
                    events,
                )? {
                    plan.restart_admission(self.config.high_watermark_frames);
                }
            }
            CompletionAdmission::InvalidateGeneration(reason) => {
                let final_output = self.output.snapshot();
                let final_media_anchor = self.media_anchor;
                let failed_generation = completion.generation;
                let failed_start_sample = completion.request.output_start_sample();
                self.render_generation_recovery_count =
                    self.render_generation_recovery_count.saturating_add(1);
                self.consecutive_render_generation_failures =
                    self.consecutive_render_generation_failures.saturating_add(1);
                let disposition = if self.consecutive_render_generation_failures
                    >= self.config.max_consecutive_render_recoveries
                {
                    self.suspend_prevalidated(plan.authority)?;
                    AudioRenderRecoveryDisposition::Blocked
                } else {
                    self.recover_prevalidated(plan.authority, true)?
                };
                plan.restart_admission(self.config.high_watermark_frames);
                if disposition == AudioRenderRecoveryDisposition::Blocked {
                    self.render_blocked = true;
                    self.recovery_preroll = false;
                }
                events.push(AudioPlaybackEvent::RenderGenerationInvalidated {
                    failed_generation,
                    restart_generation: self.generation,
                    failed_start_sample,
                    restart_anchor: plan.authority,
                    final_output,
                    final_media_anchor,
                    reason,
                    disposition,
                });
            }
        }
        Ok(())
    }
}
