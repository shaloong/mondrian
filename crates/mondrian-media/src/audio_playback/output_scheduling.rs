use super::*;

impl AudioPlayback {
    pub(super) fn poll_output_lifecycle(
        &mut self,
        mode: AudioPlaybackMode,
        plan: &mut AudioPlaybackPollPlan,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<(), AudioPlaybackError> {
        let should_poll_output =
            self.output.snapshot().is_some() || (mode.renders_pcm() && self.renderer.is_some());
        if should_poll_output {
            // Lifecycle work remains bounded and leaves later events queued for
            // the next independently preflighted poll.
            if let Some(event) = self.output.poll() {
                match event {
                    RealtimeAudioOutputEvent::Opened { stream_generation, evidence } => {
                        self.validate_output_contract()?;
                        let observed = self
                            .output
                            .snapshot()
                            .ok_or(RealtimeAudioOutputControlError::OutputUnavailable)?
                            .contract;
                        if evidence.contract != observed {
                            return Err(AudioPlaybackError::OutputNegotiationEvidenceMismatch {
                                selected: evidence.contract,
                                observed,
                            });
                        }
                        // The first physical stream attaches to an already
                        // requested transport entry. Stateful sources must
                        // render its prefix before the normal clock trim.
                        let start = if self.output_lifecycle.opened_count == 0
                            && mode.renders_pcm()
                            && self.renderer.as_ref().is_some_and(|renderer| {
                                renderer.continuity_model
                                    != AudioPcmContinuityModel::IndependentWindows
                            }) {
                            self.generation_render_anchor.unwrap_or(plan.authority)
                        } else {
                            plan.authority
                        };
                        self.latest_output_device_evidence = Some(evidence.clone());
                        self.output_lifecycle.opened_count =
                            self.output_lifecycle.opened_count.saturating_add(1);
                        self.output_lifecycle.last_opened_generation = Some(stream_generation);
                        self.stream_media_anchor = None;
                        self.consecutive_render_generation_failures = 0;
                        self.render_blocked = self.native_control_hold.is_some();
                        if self.native_control_hold.is_some() {
                            self.reprime_prevalidated(
                                plan.authority,
                                false,
                                self.renderer.clone(),
                                PcmRetirementPolicy::PreserveNativeHold,
                            )?;
                        } else if mode == AudioPlaybackMode::AwaitingSource {
                            self.suspend_prevalidated(plan.authority)?;
                        } else {
                            self.recover_prevalidated(start, false)?;
                        }
                        plan.restart_admission(self.config.high_watermark_frames);
                        events
                            .push(AudioPlaybackEvent::DeviceOpened { stream_generation, evidence });
                    }
                    RealtimeAudioOutputEvent::Lost { reason, final_snapshot } => {
                        let final_media_anchor = self
                            .stream_media_anchor
                            .filter(|(stream_generation, _)| {
                                *stream_generation == final_snapshot.stream_generation
                            })
                            .map(|(_, anchor)| anchor);
                        self.stream_media_anchor = None;
                        self.output_lifecycle.lost_count =
                            self.output_lifecycle.lost_count.saturating_add(1);
                        match reason {
                            RealtimeAudioOutputLossReason::ControlledRecycle => {
                                self.output_lifecycle.controlled_recycle_count = self
                                    .output_lifecycle
                                    .controlled_recycle_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::BackendFailure => {
                                self.output_lifecycle.backend_loss_count =
                                    self.output_lifecycle.backend_loss_count.saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DeactivationFailed => {
                                self.output_lifecycle.deactivation_failed_count = self
                                    .output_lifecycle
                                    .deactivation_failed_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DefaultDeviceChanged => {
                                self.output_lifecycle.default_device_change_count = self
                                    .output_lifecycle
                                    .default_device_change_count
                                    .saturating_add(1);
                            }
                            RealtimeAudioOutputLossReason::DeviceSelectionChanged => {
                                self.output_lifecycle.device_selection_change_count = self
                                    .output_lifecycle
                                    .device_selection_change_count
                                    .saturating_add(1);
                            }
                        }
                        self.output_lifecycle.last_lost_generation =
                            Some(final_snapshot.stream_generation);
                        self.output_lifecycle.last_loss = Some(AudioOutputLossSnapshot {
                            reason,
                            final_output: final_snapshot,
                            final_media_anchor,
                        });
                        self.invalidate_generation_without_output(plan.authority, true);
                        plan.elapsed_skip_frames = None;
                        plan.generation_rotations += 1;
                        events.push(AudioPlaybackEvent::DeviceLost {
                            reason,
                            final_output: final_snapshot,
                            final_media_anchor,
                        });
                    }
                    RealtimeAudioOutputEvent::OpenFailed { retry_after, failure } => {
                        events.push(AudioPlaybackEvent::DeviceOpenFailed { retry_after, failure });
                    }
                    RealtimeAudioOutputEvent::WorkerStartFailed { reason } => {
                        events.push(AudioPlaybackEvent::DeviceWorkerStartFailed { reason });
                    }
                    RealtimeAudioOutputEvent::WorkerStoppedUnexpectedly { reason } => {
                        self.stream_media_anchor = None;
                        self.invalidate_generation_without_output(plan.authority, true);
                        plan.elapsed_skip_frames = None;
                        plan.generation_rotations += 1;
                        events.push(AudioPlaybackEvent::DeviceWorkerStoppedUnexpectedly { reason });
                    }
                }
            }
        }

        Ok(())
    }

    pub(super) fn schedule_output(
        &mut self,
        mode: AudioPlaybackMode,
        plan: &mut AudioPlaybackPollPlan,
        events: &mut Vec<AudioPlaybackEvent>,
    ) -> Result<(), AudioPlaybackError> {
        if !mode.permits_consumption()
            && (self.output.snapshot().is_some_and(|snapshot| snapshot.active)
                || (!mode.renders_pcm() && (!self.generation_entry_pending || self.in_flight != 0)))
        {
            if !mode.renders_pcm() {
                self.suspend_prevalidated(plan.authority)?;
            } else {
                self.recover_prevalidated(plan.authority, true)?;
            }
            plan.restart_admission(self.config.high_watermark_frames);
        }

        if !mode.renders_pcm() {
            if mode == AudioPlaybackMode::Idle && self.output_generation_ready {
                self.clear_output_pcm();
            }
            self.activation_preroll_satisfied = false;
            self.recovery_preroll = false;
            self.schedule_native_diagnostics(events);
            return Ok(());
        }

        let active_output = if mode.permits_consumption() {
            self.output.snapshot().filter(|output| output.active)
        } else {
            None
        };
        if let Some(output) = active_output
            && output.stream_underrun_frames > self.last_underrun_frames
        {
            let baseline = self.underrun_baseline_frames;
            let interval_total_frames = output.underrun_frames_since(baseline);
            // Round totals, never individual polls. The last fraction can
            // complete a recovery threshold without adding a new affected frame.
            let previous = output.missing_program_frames(self.last_underrun_frames - baseline);
            let delta_frames = interval_total_frames - previous;
            self.last_underrun_frames = output.stream_underrun_frames;
            if delta_frames > 0 {
                events.push(AudioPlaybackEvent::UnderrunObserved {
                    stream_generation: output.stream_generation,
                    delta_frames,
                    interval_total_frames,
                });
            }
            if output.underrun_reaches(baseline, self.config.underrun_recovery_threshold_frames)
                && !matches!(
                    self.native_control_hold,
                    Some(NativeControlHold::AuthorPending { .. })
                )
            {
                let final_media_anchor =
                    self.media_anchor.ok_or(AudioPlaybackError::ActiveOutputMissingMediaAnchor)?;
                events.push(AudioPlaybackEvent::UnderrunRecoveryStarted {
                    stream_generation: output.stream_generation,
                    missing_frames: interval_total_frames,
                    threshold_frames: self.config.underrun_recovery_threshold_frames,
                    final_output: output,
                    final_media_anchor,
                });
                self.underrun_recovery_count = self.underrun_recovery_count.saturating_add(1);
                debug_assert!(
                    plan.generation_rotations < MAX_GENERATION_ROTATIONS_PER_POLL,
                    "poll generation-rotation bound must cover underrun recovery"
                );
                self.recover_prevalidated(plan.authority, true)?;
                plan.restart_admission(self.config.high_watermark_frames);
            }
        }

        if !self.render_blocked
            && self.output_generation_ready
            && let (Some(renderer), Some(output)) = (self.renderer.as_ref(), self.output.snapshot())
        {
            // Generation-owned DSP must acknowledge Enter before any Continue
            // can be admitted. Native control can defer Enter before it commits.
            let independent =
                renderer.continuity_model == AudioPcmContinuityModel::IndependentWindows;
            let activation_threshold = plan
                .elapsed_skip_frames
                .and_then(|skip| skip.checked_add(self.config.preroll_frames));
            // Only free space above the activation reserve can wait for a
            // larger batch. Hidden preroll includes a discarded prefix and
            // the physical queue may clip the nominal high watermark.
            let headroom = plan
                .admission_target_frames
                .saturating_sub(activation_threshold.unwrap_or(self.config.preroll_frames));
            while independent || !self.generation_entry_pending || self.in_flight == 0 {
                let capacity = self.available_pcm_frames(plan.admission_target_frames);
                let (project_start, window, wraps) = match renderer.loop_range {
                    Some(range) => {
                        let segment = range.segment_at(self.next_start_sample);
                        let until_wrap =
                            usize::try_from(segment.frames_until_wrap).unwrap_or(usize::MAX);
                        let window = self.config.chunk_frames.min(until_wrap);
                        (segment.project_start, window, segment.starts_iteration)
                    }
                    None => (self.next_start_sample, self.config.chunk_frames, false),
                };
                // Loop startup fills through the last fragment, even before
                // the first callback. Never wait for a full window if that
                // would strand a valid queue below its activation threshold.
                let priming_loop = renderer.loop_range.is_some()
                    && (!output.active || output.active_callback_consumed_frames == 0);
                let frame_count = window.min(capacity);
                if frame_count == 0 || (!priming_loop && capacity < window.min(headroom)) {
                    break;
                }
                if self.generation_entry_pending
                    && renderer
                        .validate_fresh_entry(AudioSamplePosition::new(
                            self.next_start_sample,
                            plan.authority.rate(),
                        ))
                        .is_err()
                {
                    // Native control completion can release a hold, but it
                    // cannot grant an unsupported Enter for this actual window.
                    self.render_blocked = true;
                    self.generation_render_anchor = None;
                    self.recovery_preroll = false;
                    break;
                }
                // The poll preflight proved this addition for every one of
                // the at-most `max_in_flight` admissions from either the
                // pre-poll cursor or any reprime anchor.
                let next_start_sample = self.next_start_sample + frame_count as i64;
                let generation = AudioPcmRenderGeneration::new(self.generation);
                let request = AudioPcmRenderRequest {
                    transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                    start_sample: project_start,
                    loop_position: renderer.loop_range.map(|range| AudioPcmLoopPosition {
                        range,
                        output_start_sample: self.next_start_sample,
                    }),
                    frame_count,
                    sample_rate: self.config.sample_rate,
                    channel_layout: self.config.channel_layout,
                    continuity: if self.generation_entry_pending {
                        AudioPcmContinuity::Enter(generation)
                    } else if wraps {
                        AudioPcmContinuity::Wrap(generation)
                    } else {
                        AudioPcmContinuity::Continue(generation)
                    },
                };
                let work = RenderWork::Pcm(PcmRenderWork {
                    generation: self.generation,
                    renderer_id: renderer.materialization_id,
                    request,
                    allow_window_silence: independent,
                    renderer: Arc::clone(&renderer.owner),
                    cancellation: self.generation_cancellation.clone(),
                });
                if self.render_queue.push(work).is_err() {
                    break;
                }
                if independent {
                    self.generation_entry_pending = false;
                }
                self.in_flight += 1;
                self.in_flight_frames += frame_count;
                self.next_start_sample = next_start_sample;
            }
            if !self.render_blocked
                && activation_threshold
                    .is_some_and(|required| self.output.buffered_frames() >= required)
            {
                self.activation_preroll_satisfied = true;
                self.consecutive_render_generation_failures = 0;
                if mode.permits_consumption()
                    && plan.generation_rotations == 0
                    && let (Some(activation_authority), Some(observed_callback_count)) =
                        (plan.activation_authority, plan.activation_callback_count)
                    && self.output.snapshot().is_some_and(|snapshot| !snapshot.active)
                {
                    let skip_frames =
                        plan.elapsed_skip_frames.ok_or(AudioPlaybackError::CoordinateOverflow)?;
                    let token =
                        self.quiescence_token.ok_or(AudioPlaybackError::MissingQuiescenceToken)?;
                    let activation = RealtimeAudioOutputActivation {
                        observed_callback_count,
                        discarded_frames: self.output_discarded_frames,
                        discard_through: self
                            .output_discarded_frames
                            .checked_add(skip_frames)
                            .ok_or(AudioPlaybackError::CoordinateOverflow)?,
                    };
                    match self.output.activate_after_discard(token, activation) {
                        Ok(RealtimeAudioOutputActivationOutcome::Activated) => {
                            self.output_discarded_frames = activation.discard_through;
                            self.media_anchor = Some(activation_authority);
                            self.stream_media_anchor =
                                Some((token.stream_generation, activation_authority));
                            self.recovery_preroll = false;
                        }
                        Ok(RealtimeAudioOutputActivationOutcome::CallbackAdvanced {
                            discarded_frames,
                        }) => {
                            self.output_discarded_frames = discarded_frames;
                            self.activation_preroll_satisfied = false;
                        }
                        Err(RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                            token_revision,
                            current_revision,
                        }) if current_revision > token_revision => {
                            // Device retirement won the atomic control
                            // transition. No prefix was discarded and no
                            // activation occurred; wait for frozen Lost.
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }

        // PCM admission above has priority; diagnostics share its one bounded work queue.
        self.schedule_native_diagnostics(events);
        Ok(())
    }
}
