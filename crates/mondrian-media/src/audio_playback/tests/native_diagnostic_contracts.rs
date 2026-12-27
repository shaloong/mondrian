use super::*;
use mondrian_core::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn batch() -> NativeAudioDiagnosticBatch {
    let source = NativeAudioDiagnosticSource {
        root_plan: AudioPreparedPlanId::new(),
        root_session: AudioRenderSessionId::new(),
        local_plan: AudioPreparedPlanId::new(),
        local_session: AudioRenderSessionId::new(),
        instance: AudioProcessorInstanceId::new(),
        location: NativeAudioDiagnosticLocation::Output(ProgramOutputId::new()),
        insertion: NativeAudioDiagnosticInsertion::PreFader,
        process_id: std::num::NonZeroU32::new(789).expect("owned test producer fact"),
    };
    let mut batch = NativeAudioDiagnosticBatch::new(source, NativeAudioDiagnosticLoss::default());
    for (raw, severity) in [
        NativeAudioDiagnosticSeverity::Debug,
        NativeAudioDiagnosticSeverity::Info,
        NativeAudioDiagnosticSeverity::Warning,
        NativeAudioDiagnosticSeverity::Error,
        NativeAudioDiagnosticSeverity::Fatal,
        NativeAudioDiagnosticSeverity::HostMisbehaving,
        NativeAudioDiagnosticSeverity::PluginMisbehaving,
    ]
    .into_iter()
    .enumerate()
    {
        batch
            .push(
                NativeAudioDiagnosticRecord::project(
                    raw as u64,
                    raw as i32,
                    severity,
                    NativeAudioDiagnosticMessageFacts::default(),
                    b"owned diagnostic",
                )
                .expect("fixed prefix"),
            )
            .expect("fixed batch");
    }
    batch
}

struct DiagnosticRenderer {
    queued: Mutex<Option<NativeAudioDiagnosticBatch>>,
    wide: Mutex<
        Option<(
            NativeAudioEditorAttachmentObservation,
            NativeAudioParameterObservation,
            NativeAudioAuthorProposal,
        )>,
    >,
    calls: AtomicUsize,
    thread: Mutex<Option<thread::ThreadId>>,
    entered: AtomicBool,
    release: AtomicBool,
    gated: bool,
    rejected: bool,
}
impl DiagnosticRenderer {
    fn new(gated: bool, rejected: bool) -> Arc<Self> {
        Arc::new(Self {
            queued: Mutex::new(Some(batch())),
            wide: Mutex::new(None),
            calls: AtomicUsize::new(0),
            thread: Mutex::new(None),
            entered: AtomicBool::new(false),
            release: AtomicBool::new(false),
            gated,
            rejected,
        })
    }
}
impl AudioPcmRenderer for DiagnosticRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn native_observations_supported(&self) -> bool {
        true
    }
    fn poll_native_observations(
        &self,
        _priority: Option<&mondrian_core::NativeAudioEditorTarget>,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioObservationBatch>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        *self.thread.lock() = Some(thread::current().id());
        // Take first: this models native records already drained before a
        // concurrent owner supersession. Cancellation cannot unconsume them.
        let value = self.queued.lock().take();
        let wide = self.wide.lock().take();
        self.entered.store(true, Ordering::Release);
        if self.gated {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.release.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::yield_now();
            }
        }
        if self.rejected {
            Err(MondrianError::Cancelled)
        } else {
            Ok(
                value.map(|diagnostics| mondrian_core::NativeAudioObservationBatch {
                    diagnostics: Some(diagnostics),
                    author: wide.as_ref().map(|(_, _, author)| author.clone()),
                    parameters: wide.as_ref().map(|(_, parameters, _)| parameters.clone()),
                    attachment: wide.map(|(attachment, _, _)| attachment),
                }),
            )
        }
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
}
fn wait_for(
    playback: &mut AudioPlayback,
    predicate: impl Fn(&AudioPlayback) -> bool,
) -> Vec<AudioPlaybackEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(
            playback
                .poll(AudioPlaybackMode::Idle, sample_position(0))
                .expect("actual serial control poll")
                .events,
        );
        if predicate(playback) {
            return events;
        }
        thread::yield_now();
    }
    panic!("actual diagnostic completion did not settle");
}

#[test]
fn native_attachment_media_same_completion_precedes_values_and_author_without_extra_poll() {
    for (retained, matches_attachment) in [(true, true), (false, false), (false, true)] {
        check_attachment_observation(retained, matches_attachment);
    }
}

fn check_attachment_observation(retained: bool, matches_attachment: bool) {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = DiagnosticRenderer::new(false, false);
    let diagnostic = renderer.queued.lock().as_ref().expect("owned source").source();
    let previous = NativeAudioEditorTarget {
        root_plan: diagnostic.root_plan,
        root_session: diagnostic.root_session,
        local_plan: diagnostic.local_plan,
        local_session: diagnostic.local_session,
        instance: diagnostic.instance,
        owner: NativeAudioEditorOccurrenceOwner::Output(match diagnostic.location {
            NativeAudioDiagnosticLocation::Output(output) => output,
            _ => panic!("owned output"),
        }),
        insertion: NativeAudioEditorInsertion::PreFader,
        continuity_epoch: None,
        binding: AudioProcessorBindingId::new(),
        installed_generation: std::num::NonZeroU64::new(1).expect("observed metadata"),
    };
    let mut current = previous;
    current.binding = AudioProcessorBindingId::new();
    current.continuity_epoch = Some(41);
    let attachment = NativeAudioEditorAttachmentObservation {
        previous,
        current,
        process_id: std::num::NonZeroU32::new(789).expect("owned PID"),
        object_serial: std::num::NonZeroU64::new(2).expect("owned object"),
        retained,
    };
    let id = ParameterId::new("owned.param").expect("id");
    let parameters = NativeAudioParameterObservation::project(
        current,
        attachment.process_id,
        attachment.object_serial,
        3,
        vec![NativeAudioParameterFact {
            revision: 3,
            parameter: id.clone(),
            event_flags: 0,
            value_bits: Some(0.75_f64.to_bits()),
            author_value_bits: None,
            origin: NativeAudioParameterObservationOrigin::MainQuery { rescan_flags: 0 },
            hidden: None,
            periodic: None,
            name: None,
            module: None,
            info_flags: None,
            display: None,
        }],
    )
    .expect("owned facts");
    let author = NativeAudioAuthorProposal::project(
        current,
        SequenceId::new(),
        3,
        NativeAudioAuthorBoundaryFacts {
            completion: NativeAudioAuthorCompletion::ParametersOnly,
            open_parameter_edits: 0,
            group_depth: 0,
        },
        vec![NativeAudioAuthorCallback::Parameter {
            parameter: id,
            phase: NativeAudioParameterCallbackPhase::Value,
            value_bits: Some(0.75_f64.to_bits()),
        }],
        None,
    )
    .expect("owned proposal");
    *renderer.wide.lock() = Some((attachment, parameters, author));
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual slot");
    let renderer_id = playback.renderer.as_ref().unwrap().materialization_id;
    let mut installed_attachment = previous;
    if !matches_attachment {
        installed_attachment.binding = AudioProcessorBindingId::new();
    }
    playback.native_editor_attachment = Some((renderer_id, installed_attachment));

    let events = wait_for(&mut playback, |playback| {
        renderer.calls.load(Ordering::Relaxed) > 0 && playback.native_diagnostic_in_flight.is_none()
    });
    let at=events.iter().position(|event|matches!(event,AudioPlaybackEvent::NativeEditorAttachmentObserved {observation,..} if **observation==attachment)).expect("actual attachment completion");
    let values = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeParameterObservationsObserved { .. }
            )
        })
        .expect("same facts");
    let author = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorProposalObserved { .. }
            )
        })
        .expect("same proposal");
    assert!(
        at < values && values < author,
        "same admitted target must precede author/value surface admission"
    );
    assert_eq!(
        playback.native_editor_attachment,
        (retained || !matches_attachment).then_some((renderer_id, installed_attachment)),
        "only the exact detached view may release the attachment obligation"
    );
    assert_eq!(
        renderer.calls.load(Ordering::Relaxed),
        1,
        "one existing Poll work, no attachment-only queue"
    );
}

#[test]
fn native_diagnostic_media_paused_serial_completion_preserves_all_levels_without_pcm_or_editor_binding(
) {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = DiagnosticRenderer::new(false, false);
    let expected = renderer.queued.lock().clone().expect("independent expected observation");
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual slot");
    let events = wait_for(&mut playback, |playback| {
        renderer.calls.load(Ordering::Relaxed) > 0 && playback.native_diagnostic_in_flight.is_none()
    });
    let observed = events
        .iter()
        .find_map(|event| {
            if let AudioPlaybackEvent::NativeDiagnosticsObserved { batch, .. } = event {
                Some(batch)
            } else {
                None
            }
        })
        .expect("accepted actual serial completion");
    assert_eq!(observed.as_ref(), &expected);
    assert_ne!(*renderer.thread.lock(), Some(thread::current().id()));
    assert_eq!(playback.snapshot(AudioPlaybackMode::Idle).in_flight, 0);
    assert_eq!(
        playback.native_owner_binding_status(),
        None,
        "diagnostics are independent of editor object capability"
    );
    for _ in 0..16 {
        assert!(playback
            .poll(AudioPlaybackMode::Idle, sample_position(0))
            .expect("bounded repeated UI polls")
            .events
            .iter()
            .all(|event| !matches!(event, AudioPlaybackEvent::NativeDiagnosticsObserved { .. })));
    }
    assert_eq!(
        renderer.calls.load(Ordering::Relaxed),
        1,
        "UI poll rate cannot create duplicate control work"
    );
}

#[test]
fn native_diagnostic_media_adapter_refusal_does_not_invalidate_or_substitute_valid_pcm() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = DiagnosticRenderer::new(false, true);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("valid graph");
    let events = wait_for(&mut playback, |playback| {
        renderer.calls.load(Ordering::Relaxed) > 0 && playback.native_diagnostic_in_flight.is_none()
    });
    assert!(events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::NativeObservationPollRefused {
            reason: AudioNativeObservationPollRefusal::ProcessorRejected,
            ..
        }
    )));
    poll_until_settled(&mut playback, sample_position(0));
    let state = playback.snapshot(AudioPlaybackMode::Consume);
    assert_eq!(state.render_substitution_count, 0);
    assert_eq!(state.render_generation_recovery_count, 0);
    assert!(playback.renderer.is_some());
}

#[test]
fn native_diagnostic_media_drained_old_source_cannot_publish_after_seek_and_reports_exact_discard_count(
) {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = DiagnosticRenderer::new(true, false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("old graph");
    let _ = playback
        .poll(AudioPlaybackMode::Idle, sample_position(0))
        .expect("admit one actual control");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(renderer.entered.load(Ordering::Acquire));
    playback.reprime(sample_position(100)).expect("explicit fresh seek");
    renderer.release.store(true, Ordering::Release);
    let events = wait_for(&mut playback, |playback| {
        playback.native_diagnostic_discarded_records() == 7
    });
    assert!(events
        .iter()
        .all(|event| !matches!(event, AudioPlaybackEvent::NativeDiagnosticsObserved { .. })));
    assert_eq!(playback.native_diagnostic_discarded_records(), 7);
    assert_eq!(playback.render_generation_recovery_count, 0);
}

#[test]
fn native_diagnostic_media_same_renderer_and_generation_still_refuse_superseded_actual_slot_claim()
{
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = DiagnosticRenderer::new(true, false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("old graph");
    let generation = playback.generation;
    let renderer_id = playback.renderer.as_ref().expect("actual slot").materialization_id;
    let _ = playback
        .poll(AudioPlaybackMode::Idle, sample_position(0))
        .expect("admit control");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(renderer.entered.load(Ordering::Acquire));
    // Negative admission oracle: mint no fake claim. Change the actual Core
    // source incarnation while leaving the same renderer/generation fields.
    let (registration, _) =
        playback.owner_installation.register().expect("fresh actual registration");
    let expected = playback.owner_installation.current_claim().expect("actual source metadata");
    let reserved = playback
        .owner_installation
        .reserve_install(&registration, expected.as_ref())
        .expect("actual CAS preflight");
    playback
        .owner_installation
        .begin_commit(reserved)
        .expect("actual Core guard")
        .commit()
        .expect("real superseding incarnation");
    assert_eq!(playback.generation, generation);
    assert_eq!(
        playback.renderer.as_ref().expect("same Arc slot").materialization_id,
        renderer_id
    );
    renderer.release.store(true, Ordering::Release);
    let events = wait_for(&mut playback, |playback| {
        playback.native_diagnostic_discarded_records() == 7
    });
    assert!(events
        .iter()
        .all(|event| !matches!(event, AudioPlaybackEvent::NativeDiagnosticsObserved { .. })));
    assert_eq!(playback.native_diagnostic_discarded_records(), 7);
}
