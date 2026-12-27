use super::*;
use mondrian_core::{
    NativeChildSettlementError as SettlementError, NativeChildSettlementRegistrar as Registrar,
};

// Intentionally omits aggregate forwarding, even though its inner host
// adapter is trusted. A capability query must not turn this into NA.
struct UnknownRenderer(RecordingRenderer);
impl AudioPcmRenderer for UnknownRenderer {
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.0.render(request, cancellation)
    }
}

// Portable ownership model only: it retains the actual counted scope,
// never a Child, Runtime or fake native-process success statement.
struct RetainedScopeRenderer {
    pcm: RecordingRenderer,
    registrar: Mutex<Option<Registrar>>,
}
impl AudioPcmRenderer for RetainedScopeRenderer {
    fn bind_native_child_settlement(&self, registrar: &Registrar) -> Result<(), SettlementError> {
        let mut current = self.registrar.lock();
        if let Some(current) = current.as_ref() {
            if current.same_domain(registrar) {
                return Ok(());
            }
            current.mark_unavailable();
            registrar.mark_unavailable();
            return Err(SettlementError::ForeignDomain);
        }
        *current = Some(registrar.try_fork()?);
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.pcm.render(request, cancellation)
    }
}

fn pcm(requests: &Arc<Mutex<Vec<AudioPcmRenderRequest>>>) -> RecordingRenderer {
    RecordingRenderer {
        requests: requests.clone(),
        wrong_frame_count: false,
    }
}

#[test]
fn cold_registrar_uses_original_prepare_domain_and_counts_uninstalled_owner() {
    let (output, _) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    let cold = playback.native_child_settlement_registrar().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let renderer = Arc::new(RetainedScopeRenderer {
        pcm: pcm(&requests),
        registrar: Mutex::new(Some(cold)),
    });
    // The actual prepare observer must use this same original tracker.
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .unwrap();
    let witness = playback.native_child_settlement_registrar().unwrap();
    assert!(renderer.registrar.lock().as_ref().unwrap().same_domain(&witness));
    drop(witness);
    let evidence = playback.shutdown_and_wait();
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert_eq!(evidence.foreign_owner_panics, 0);
    assert_eq!(evidence.foreign_owner_abandonments, 0);
    drop(renderer);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn cold_registrar_acquisition_failure_keeps_original_pcm_admission() {
    let (output, _) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    assert!(playback.foreign_owner_retirements.seal());
    assert!(matches!(
        playback.native_child_settlement_registrar(),
        Err(SettlementError::Closed)
    ));
    let requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(0),
            Arc::new(pcm(&requests)),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .unwrap();
    poll_until_settled(&mut playback, sample_position(0));
    assert!(!requests.lock().is_empty());
    let evidence = playback.shutdown_and_wait();
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert_eq!(evidence.foreign_owner_panics, 0);
    assert_eq!(evidence.foreign_owner_abandonments, 0);
}

#[test]
fn aggregate_unknown_is_unavailable_without_changing_pcm_admission() {
    for unknown in [false, true] {
        let (output, _) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let renderer: Arc<dyn AudioPcmRenderer> = if unknown {
            Arc::new(UnknownRenderer(pcm(&requests)))
        } else {
            Arc::new(pcm(&requests))
        };
        playback
            .prepare(
                sample_position(0),
                renderer,
                AudioPcmContinuityModel::IndependentWindows,
            )
            .expect("observation does not alter Source admission");
        poll_until_settled(&mut playback, sample_position(0));
        assert!(!requests.lock().is_empty(), "same ordinary PCM execution");
        let evidence = playback.shutdown_and_wait();
        assert_eq!(evidence.foreign_owner_panics, 0);
        assert_eq!(evidence.foreign_owner_abandonments, 0);
        assert_eq!(evidence.all_workers_terminated(), !unknown);
        assert_eq!(
            evidence.shutdown_resource_facts_complete_at_deadline,
            !unknown
        );
        assert_eq!(
            evidence.shutdown_owner_lifetime_unresolved_at_deadline,
            unknown
        );
    }
}

#[test]
fn external_renderer_scope_keeps_shutdown_unresolved() {
    let (output, _) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let renderer =
        Arc::new(RetainedScopeRenderer { pcm: pcm(&requests), registrar: Mutex::new(None) });
    let tracker = playback.foreign_owner_retirements.clone();
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .unwrap();
    poll_until_settled(&mut playback, sample_position(0));
    let evidence = playback.shutdown_and_wait();
    assert!(!evidence.all_workers_terminated());
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(
        !tracker.seal(),
        "same external Arc still holds its prospective scope"
    );
    drop(renderer);
    assert!(
        tracker.seal(),
        "real final Arc Drop ends that scope after sealing"
    );
    assert!(
        !evidence.all_workers_terminated(),
        "receipt never changes retrospectively"
    );
}

#[test]
fn same_arc_rebind_preserves_original_domain_and_sticky_failure() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let renderer =
        Arc::new(RetainedScopeRenderer { pcm: pcm(&requests), registrar: Mutex::new(None) });
    let (output_a, _) = fake_output();
    let mut a = AudioPlayback::with_output(test_config(), output_a).unwrap();
    a.prepare(
        sample_position(0),
        renderer.clone(),
        AudioPcmContinuityModel::IndependentWindows,
    )
    .unwrap();
    // A repeated same-source prepare reaches observation again without
    // minting a replacement domain for the retained renderer.
    a.prepare(
        sample_position(0),
        renderer.clone(),
        AudioPcmContinuityModel::IndependentWindows,
    )
    .unwrap();
    let old = a.foreign_owner_retirements.clone();
    let old_domain = Registrar::try_new(old.clone()).expect("original domain witness");
    let (output_b, _) = fake_output();
    let mut b = AudioPlayback::with_output(test_config(), output_b).unwrap();
    let new = b.foreign_owner_retirements.clone();
    b.prepare(
        sample_position(0),
        renderer.clone(),
        AudioPcmContinuityModel::IndependentWindows,
    )
    .expect("observation rejection alone does not change existing Source policy");
    let original = renderer.registrar.lock();
    assert!(original.as_ref().expect("original registrar remains").same_domain(&old_domain));
    let raw: Arc<dyn mondrian_core::NativeChildSettlementReporter> = old.clone();
    assert!(matches!(
        Registrar::try_new(raw),
        Err(SettlementError::Unavailable)
    ));
    assert!(!new.seal());
    drop(original);
    drop(old_domain);
    drop(renderer);
    let a_receipt = a.shutdown_and_wait();
    let b_receipt = b.shutdown_and_wait();
    assert!(!a_receipt.all_workers_terminated());
    assert!(!b_receipt.all_workers_terminated());
    assert!(!old.seal(), "foreign rebind cannot clear the old failure");
}

#[test]
fn unknown_binding_is_observed_before_both_prepare_retirement_paths() {
    for continuity in [
        AudioPcmContinuityModel::IndependentWindows,
        AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
    ] {
        let (output, _) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let anchor = if continuity == AudioPcmContinuityModel::IndependentWindows {
            AudioSamplePosition::new(0, AudioSampleRate::new(2_000).unwrap())
        } else {
            sample_position(1)
        };
        let result = playback.prepare(
            anchor,
            Arc::new(UnknownRenderer(pcm(&Arc::new(Mutex::new(Vec::new()))))),
            continuity,
        );
        let expected = if continuity == AudioPcmContinuityModel::IndependentWindows {
            AudioPlaybackError::InvalidSampleAnchor(AudioTimeError::RateMismatch {
                left: 2_000,
                right: 1_000,
            })
        } else {
            AudioPlaybackError::FreshEntryOriginMismatch {
                required: sample_position(0),
                actual: sample_position(1),
            }
        };
        assert_eq!(result, Err(expected), "original refusal is preserved");
        let evidence = playback.shutdown_and_wait();
        assert!(!evidence.all_workers_terminated());
        assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
        assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    }
}

struct PanickingAggregate {
    opaque: bool,
    payload_dropped: Arc<AtomicBool>,
}
impl AudioPcmRenderer for PanickingAggregate {
    fn bind_native_child_settlement(&self, _registrar: &Registrar) -> Result<(), SettlementError> {
        if self.opaque {
            std::panic::panic_any(DropProbe { dropped: self.payload_dropped.clone() });
        }
        panic!("controlled aggregate binding panic");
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

#[test]
fn aggregate_binding_panic_is_caught_and_keeps_foreign_evidence() {
    for opaque in [false, true] {
        let (output, _) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let payload_dropped = Arc::new(AtomicBool::new(false));
        playback
            .prepare(
                sample_position(0),
                Arc::new(PanickingAggregate { opaque, payload_dropped: payload_dropped.clone() }),
                AudioPcmContinuityModel::IndependentWindows,
            )
            .expect("observer panic alone does not revoke Source admission");
        poll_until_settled(&mut playback, sample_position(0));
        let evidence = playback.shutdown_and_wait();
        assert_eq!(evidence.foreign_owner_panics, 1);
        assert_eq!(evidence.foreign_owner_abandonments, u32::from(opaque));
        assert!(!evidence.all_workers_terminated());
        assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(!payload_dropped.load(Ordering::Acquire));
    }
}
