use super::*;

/// Drive the exact in-flight heterogeneous Viewer completion and discard any
/// late callbacks from previously abandoned submissions.
///
/// Returns `true` while an exact candidate is still in flight, in which case
/// the caller must not clear renderer frame resources or issue another Viewer
/// submission.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ViewerHeterogeneousCompletionDrive {
    pub(super) redraw_required: bool,
    pub(super) next_wake: Option<Instant>,
}

fn defer_viewer_gpu_cleanup(
    session: &mut AppUiWindowSession,
    requested: WindowViewerGpuDeferredCleanup,
) {
    session.viewer_gpu_deferred_cleanup = match (session.viewer_gpu_deferred_cleanup, requested) {
        (WindowViewerGpuDeferredCleanup::Reset, _) | (_, WindowViewerGpuDeferredCleanup::Reset) => {
            WindowViewerGpuDeferredCleanup::Reset
        }
        (WindowViewerGpuDeferredCleanup::ClearFrameResources, _)
        | (_, WindowViewerGpuDeferredCleanup::ClearFrameResources) => {
            WindowViewerGpuDeferredCleanup::ClearFrameResources
        }
        _ => WindowViewerGpuDeferredCleanup::None,
    };
}

fn apply_deferred_viewer_gpu_cleanup(session: &mut AppUiWindowSession) {
    if session.viewer_gpu_submissions.is_occupied() {
        return;
    }
    match std::mem::take(&mut session.viewer_gpu_deferred_cleanup) {
        WindowViewerGpuDeferredCleanup::None => {}
        WindowViewerGpuDeferredCleanup::ClearFrameResources => {
            session.viewer_gpu_execution.clear_frame_resources();
        }
        WindowViewerGpuDeferredCleanup::Reset => {
            session.viewer_gpu_execution.invalidate_frame_generation()
        }
    }
}

fn retire_window_viewer_gpu_registration(
    session: &mut AppUiWindowSession,
    _host: &AppUiHost,
    owner: &mut WindowViewerGpuSubmissionOwner,
) {
    if owner.texture_registered {
        owner.texture_registered = false;
        session.frame_renderer.unregister_external_texture(&owner.texture_key);
    }
}

pub(super) fn retire_window_published_gpu_output(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
) -> bool {
    unregister_program_scopes_textures(session);
    let outputs = session.viewer_gpu_presentation.publications.drain();
    let mut retired = false;
    for published in outputs.into_iter().flatten() {
        retired = true;
        session
            .frame_renderer
            .unregister_external_texture(published.artifact().texture_key());
        let _ = host.clear_external_viewer_frame_for_artifact(
            published.output_key(),
            published.artifact().texture_key().as_str(),
        );
        drop(published);
    }
    retired
}

pub(super) fn begin_window_viewer_gpu_quarantine(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    quarantine: ViewerGpuSubmissionQuarantine,
    cleanup: WindowViewerGpuDeferredCleanup,
) {
    if let Some(published) = session
        .viewer_gpu_presentation
        .take_published_output_for_submission(quarantine.submission_id)
    {
        if session.program_scopes_submission_id == Some(published.source_submission_id()) {
            unregister_program_scopes_textures(session);
        }
        session
            .frame_renderer
            .unregister_external_texture(published.artifact().texture_key());
        let _ = host.clear_external_viewer_frame_for_artifact(
            published.output_key(),
            published.artifact().texture_key().as_str(),
        );
        drop(published);
    }
    if let Some(owner) = session.viewer_gpu_submissions.owner_mut(quarantine.submission_id) {
        if owner.texture_registered {
            owner.texture_registered = false;
            session.frame_renderer.unregister_external_texture(&owner.texture_key);
        }
        if let Some(terminal) = owner.terminal.take() {
            let _ = host.fail_heterogeneous_viewer_gpu(terminal);
        }
    }
    defer_viewer_gpu_cleanup(session, cleanup);
    tracing::warn!(
        submission_id = quarantine.submission_id.get(),
        reason = ?quarantine.reason,
        "Viewer GPU submission entered retirement-only quarantine"
    );
}

fn publish_completed_window_viewer_gpu_owner(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    device: &wgpu::Device,
    submission_id: ViewerGpuSubmissionId,
    owner: &mut WindowViewerGpuSubmissionOwner,
) -> bool {
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        tracing::warn!(
            submission_id = submission_id.get(),
            reason = terminal.reason,
            "completed Window Viewer output was not published from a terminal device generation"
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        return false;
    }
    if !owner.texture_registered {
        tracing::error!(
            submission_id = submission_id.get(),
            "completed Window publication has no registered texture artifact"
        );
        return false;
    }
    let Some(output_lease) = owner.output_lease.take() else {
        tracing::error!(
            submission_id = submission_id.get(),
            "completed Window publication has no physical output lease"
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        return false;
    };
    let disposition = host.set_external_viewer_frame(
        &owner.frame,
        owner.texture_key.as_str().to_owned(),
        owner.presentation,
    );
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        let _ = host.clear_external_viewer_frame_for_artifact(
            &owner.frame.output_key,
            owner.texture_key.as_str(),
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        drop(output_lease);
        tracing::warn!(
            submission_id = submission_id.get(),
            reason = terminal.reason,
            "completed Window Viewer publication raced a terminal device generation and was revoked"
        );
        return false;
    }
    match disposition {
        FramePresentationDisposition::Presented(_) | FramePresentationDisposition::NoDemand => {
            let previous = session.viewer_gpu_presentation.publications.publish_current(
                submission_id,
                owner.frame.output_key.clone(),
                owner.publication_artifact(),
                output_lease,
            );
            owner.texture_registered = false;
            register_current_window_program_scopes(session, device);
            if let Some(previous) = previous {
                session
                    .frame_renderer
                    .unregister_external_texture(previous.artifact().texture_key());
                drop(previous);
            }
            session
                .viewer_gpu_output_telemetry
                .record_registered_frame(owner.stage_diagnostics);
            true
        }
        FramePresentationDisposition::DroppedLate(_) => {
            retire_window_viewer_gpu_registration(session, host, owner);
            drop(output_lease);
            false
        }
        FramePresentationDisposition::OutputRejected
        | FramePresentationDisposition::LostAuthority => {
            session
                .viewer_gpu_output_telemetry
                .record_rejected_external_frame(owner.stage_diagnostics);
            retire_window_viewer_gpu_registration(session, host, owner);
            drop(output_lease);
            false
        }
    }
}

pub(super) fn poll_viewer_heterogeneous_completion(
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
) -> ViewerHeterogeneousCompletionPoll {
    let now = Instant::now();
    let mut observation_time = now;
    let mut device_failure = None;
    let mut callback_barrier_observed = false;
    while let Some(observation) = session.viewer_gpu_device_progress.try_observe() {
        match observation {
            ViewerGpuDeviceProgressObservation::WaitSatisfied { submission_id, observed_at } => {
                // Callback retirement can open the next slot before this
                // non-authoritative observation is drained. Never let the old
                // physical identity affect a replacement lifecycle.
                if session.viewer_gpu_submissions.contains(submission_id) {
                    observation_time = observation_time.max(observed_at);
                    callback_barrier_observed = true;
                }
            }
            ViewerGpuDeviceProgressObservation::RendererCleanupSatisfied { .. } => {
                // The wake opens a retry opportunity; this cleanup barrier has
                // no semantic completion or lifecycle-deadline authority.
            }
            ViewerGpuDeviceProgressObservation::DevicePollFailed {
                submission_id,
                reason,
                observed_at,
            } => {
                observation_time = observation_time.max(observed_at);
                device_failure = Some((Some(submission_id), reason));
            }
        }
    }
    // The callback-installed terminal is authoritative even with no active
    // submission and even if a work-done observation arrived from the same
    // `Device::poll`. This also drives revocation of an ordinary current slot.
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        observation_time = observation_time.max(terminal.observed_at);
        device_failure = Some((terminal.submission_id, terminal.reason));
    }
    let mut submission_poll = if callback_barrier_observed {
        session.viewer_gpu_submissions.poll(observation_time)
    } else {
        session.viewer_gpu_submissions.poll_deadline_only(observation_time)
    };
    if let ViewerGpuSubmissionPoll::Completed(completed) = &mut submission_poll {
        if let Some((failed_submission_id, error)) = device_failure {
            let failure_context =
                window_viewer_gpu_generation_failure_context(failed_submission_id);
            if completed.quarantine_reason.is_none() {
                completed.quarantine_reason =
                    Some(ViewerGpuSubmissionQuarantineReason::DevicePollFailed(
                        format!("device generation terminal {failure_context}: {error}"),
                    ));
            }
            let fallback_reason = format!(
                "Viewer GPU device generation failed {failure_context} while completing submission {}; GPU output remains disabled until the generation is rebuilt: {error}",
                completed.submission_id.get()
            );
            host.record_preview_gpu_output_blocker(
                &PreviewGpuOutputBlocker::CpuFallbackRequested { reason: fallback_reason.clone() },
            );
            host.request_viewer_cpu_fallback(fallback_reason);
            unregister_program_scopes_textures(session);
            if !retire_window_published_gpu_output(session, host) {
                host.clear_external_viewer_frame();
            }
        }
        return resolve_window_viewer_gpu_submission_poll(session, host, device, submission_poll);
    }
    if let ViewerGpuSubmissionPoll::Pending { submission_id, .. } = &submission_poll {
        if let Some((failed_submission_id, error)) = device_failure {
            let failure_context =
                window_viewer_gpu_generation_failure_context(failed_submission_id);
            let generation_reason = format!(
                "device generation terminal {failure_context} while submission {} remained active: {error}",
                submission_id.get()
            );
            let quarantines = session
                .viewer_gpu_submissions
                .quarantine_all_after_device_failure(generation_reason);
            if let Some(first) = quarantines.first() {
                let fallback_reason = format!(
                    "Viewer GPU device generation failed while driving submission {}; GPU output remains disabled until the generation is rebuilt: {error}",
                    first.submission_id.get()
                );
                host.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::CpuFallbackRequested {
                        reason: fallback_reason.clone(),
                    },
                );
                host.request_viewer_cpu_fallback(fallback_reason);
                for quarantine in quarantines {
                    begin_window_viewer_gpu_quarantine(
                        session,
                        host,
                        quarantine,
                        WindowViewerGpuDeferredCleanup::Reset,
                    );
                }
                unregister_program_scopes_textures(session);
                if !retire_window_published_gpu_output(session, host) {
                    host.clear_external_viewer_frame();
                }
                return ViewerHeterogeneousCompletionPoll::TerminalChange;
            }
        }
    } else if let Some((failed_submission_id, error)) = device_failure {
        let failure_context = window_viewer_gpu_generation_failure_context(failed_submission_id);
        let fallback_reason = format!(
            "Viewer GPU device generation failed {failure_context}; GPU output remains disabled until the generation is rebuilt: {error}"
        );
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::CpuFallbackRequested {
            reason: fallback_reason.clone(),
        });
        host.request_viewer_cpu_fallback(fallback_reason);
        unregister_program_scopes_textures(session);
        if !retire_window_published_gpu_output(session, host) {
            host.clear_external_viewer_frame();
        }
    }
    resolve_window_viewer_gpu_submission_poll(session, host, device, submission_poll)
}

fn window_viewer_gpu_generation_failure_context(
    submission_id: Option<ViewerGpuSubmissionId>,
) -> String {
    submission_id.map_or_else(
        || "outside an active Viewer submission".to_owned(),
        |submission_id| format!("after submission {}", submission_id.get()),
    )
}

fn resolve_window_viewer_gpu_submission_poll(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    device: &wgpu::Device,
    poll: ViewerGpuSubmissionPoll<
        WindowViewerGpuSubmissionOwner,
        ViewerHeterogeneousGpuCompletedBatch,
    >,
) -> ViewerHeterogeneousCompletionPoll {
    match poll {
        ViewerGpuSubmissionPoll::Idle => {
            apply_deferred_viewer_gpu_cleanup(session);
            ViewerHeterogeneousCompletionPoll::Idle
        }
        ViewerGpuSubmissionPoll::Pending { .. } => ViewerHeterogeneousCompletionPoll::Pending,
        ViewerGpuSubmissionPoll::QuarantineStarted(quarantine) => {
            host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "heterogeneous_viewer_gpu_completion_timeout".to_owned(),
                reason: format!(
                    "Viewer GPU submission {} exceeded its non-renewing {:?} completion deadline",
                    quarantine.submission_id.get(),
                    VIEWER_HETEROGENEOUS_COMPLETION_TIMEOUT,
                ),
            });
            begin_window_viewer_gpu_quarantine(
                session,
                host,
                quarantine,
                WindowViewerGpuDeferredCleanup::ClearFrameResources,
            );
            ViewerHeterogeneousCompletionPoll::TerminalChange
        }
        ViewerGpuSubmissionPoll::RetiredAfterQuarantine(retired) => {
            // The exact completion callback never arrived within the bounded
            // grace after quarantine. Retire the owner through the same
            // retirement path without callback evidence.
            let quarantine = ViewerGpuSubmissionQuarantine {
                submission_id: retired.submission_id,
                reason: retired.reason,
            };
            begin_window_viewer_gpu_quarantine(
                session,
                host,
                quarantine,
                WindowViewerGpuDeferredCleanup::ClearFrameResources,
            );
            let mut owner = retired.owner;
            if owner.texture_registered {
                owner.texture_registered = false;
                session.frame_renderer.unregister_external_texture(&owner.texture_key);
            }
            if let Some(terminal) = owner.terminal.take() {
                let _ = host.fail_heterogeneous_viewer_gpu(terminal);
            }
            ViewerHeterogeneousCompletionPoll::TerminalChange
        }
        ViewerGpuSubmissionPoll::Completed(completed) => {
            complete_window_viewer_gpu_submission(session, host, device, completed);
            apply_deferred_viewer_gpu_cleanup(session);
            ViewerHeterogeneousCompletionPoll::TerminalChange
        }
    }
}

fn complete_window_viewer_gpu_submission(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    device: &wgpu::Device,
    completed: ViewerGpuCompletedSubmission<
        WindowViewerGpuSubmissionOwner,
        ViewerHeterogeneousGpuCompletedBatch,
    >,
) {
    let ViewerGpuCompletedSubmission {
        submission_id,
        mut owner,
        completion,
        completion_observed_at,
        mut quarantine_reason,
    } = completed;
    tracing::debug!(
        target: "mondrian_app::viewer_submission",
        submission_id = submission_id.get(),
        frame = owner.frame.frame,
        candidate_id = owner.frame.candidate_id(),
        generation = owner.frame.generation(),
        playback_intent = ?owner.frame.playback_intent(),
        callback_consumption_delay_us = completion_observed_at.elapsed().as_micros(),
        ?quarantine_reason,
        "Window Viewer consumed exact GPU completion"
    );
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        quarantine_reason.get_or_insert_with(|| {
            ViewerGpuSubmissionQuarantineReason::DevicePollFailed(format!(
                "device generation terminal {}: {}",
                window_viewer_gpu_generation_failure_context(terminal.submission_id),
                terminal.reason
            ))
        });
    }
    if quarantine_reason.is_some() {
        if let Some(published) = session
            .viewer_gpu_presentation
            .take_published_output_for_submission(submission_id)
        {
            if session.program_scopes_submission_id == Some(published.source_submission_id()) {
                unregister_program_scopes_textures(session);
            }
            session
                .frame_renderer
                .unregister_external_texture(published.artifact().texture_key());
            let _ = host.clear_external_viewer_frame_for_artifact(
                published.output_key(),
                published.artifact().texture_key().as_str(),
            );
            drop(published);
        }
        retire_window_viewer_gpu_registration(session, host, &mut owner);
        if let Some(terminal) = owner.terminal.take() {
            let _ = host.fail_heterogeneous_viewer_gpu(terminal);
        }
        return;
    }
    let Some(terminal) = owner.terminal.take() else {
        // Ordinary publication is queue-ordered. Its lease already moved into
        // the current physical slot on success; this callback only retires the
        // submitted frame/media owner.
        retire_window_viewer_gpu_registration(session, host, &mut owner);
        return;
    };
    match host.finalize_heterogeneous_viewer_gpu(
        terminal,
        &completion,
        owner.frame.is_successor_preparation(),
    ) {
        Ok(PreviewVisualGpuCompletionDisposition::PublishCurrent) => {
            let _ = publish_completed_window_viewer_gpu_owner(
                session,
                host,
                device,
                submission_id,
                &mut owner,
            );
        }
        Ok(PreviewVisualGpuCompletionDisposition::PrepareSuccessor) => {
            let _ = retain_completed_window_viewer_gpu_successor(
                session,
                host,
                submission_id,
                &mut owner,
            );
        }
        Ok(
            PreviewVisualGpuCompletionDisposition::Release
            | PreviewVisualGpuCompletionDisposition::TerminalCandidate(_),
        ) => retire_window_viewer_gpu_registration(session, host, &mut owner),
        Err(error) => {
            retire_window_viewer_gpu_registration(session, host, &mut owner);
            host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "heterogeneous_viewer_gpu_evidence".to_owned(),
                reason: error.clone(),
            });
            tracing::warn!("heterogeneous Viewer completion evidence rejected: {error}");
        }
    }
}

fn retain_completed_window_viewer_gpu_successor(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    submission_id: ViewerGpuSubmissionId,
    owner: &mut WindowViewerGpuSubmissionOwner,
) -> bool {
    if !owner.frame.is_successor_preparation()
        || owner.frame.presentation_ticket().is_some()
        || !owner.texture_registered
    {
        tracing::error!(
            submission_id = submission_id.get(),
            "completed heterogeneous successor has an invalid publication contract"
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        return false;
    }
    let Some(output_lease) = owner.output_lease.take() else {
        tracing::error!(
            submission_id = submission_id.get(),
            "completed heterogeneous successor has no physical output lease"
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        return false;
    };
    let Some(visible_output) = mondrian_ui_widgets::ViewerExternalTextureFrame::new_spatial(
        owner.texture_key.as_str().to_owned(),
        owner.frame.width,
        owner.frame.height,
        owner.presentation,
    ) else {
        retire_window_viewer_gpu_registration(session, host, owner);
        drop(output_lease);
        return false;
    };
    host.register_prepared_viewer_gpu_successor(&owner.frame, visible_output);
    if session.viewer_gpu_device_progress.generation_terminal().is_some() {
        let _ = host.clear_external_viewer_frame_for_artifact(
            &owner.frame.output_key,
            owner.texture_key.as_str(),
        );
        retire_window_viewer_gpu_registration(session, host, owner);
        drop(output_lease);
        return false;
    }
    owner.texture_registered = false;
    if let Some(previous) = session.viewer_gpu_presentation.publications.publish_prepared(
        submission_id,
        owner.frame.output_key.clone(),
        owner.publication_artifact(),
        output_lease,
    ) {
        session
            .frame_renderer
            .unregister_external_texture(previous.artifact().texture_key());
        let _ = host.clear_external_viewer_frame_for_artifact(
            previous.output_key(),
            previous.artifact().texture_key().as_str(),
        );
        drop(previous);
    }
    session
        .viewer_gpu_output_telemetry
        .record_registered_frame(owner.stage_diagnostics);
    observe_window_viewer_gpu_preroll(session, host);
    true
}

pub(super) fn drive_viewer_heterogeneous_completion(
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    now: Instant,
) -> ViewerHeterogeneousCompletionDrive {
    let poll = poll_viewer_heterogeneous_completion(device, session, host);
    ViewerHeterogeneousCompletionDrive {
        redraw_required: poll == ViewerHeterogeneousCompletionPoll::TerminalChange
            && host.has_pending_ui_refresh(),
        next_wake: session.viewer_gpu_submissions.next_wake().map(|wake| wake.max(now)),
    }
}
