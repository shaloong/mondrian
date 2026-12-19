use super::render_worker::{
    publish_render_completion, stabilize_render_result, supervise_render_worker,
};
mod host_output_fader_contracts;
mod native_parameter_query_contracts;
mod source_close_contracts;
use super::*;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[derive(Debug)]
struct DropProbe {
    dropped: Arc<AtomicBool>,
}

impl fmt::Display for DropProbe {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("opaque Audio Playback test owner")
    }
}

impl std::error::Error for DropProbe {}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

fn output_contract(
    sample_rate: u32,
    channel_layout: AudioChannelLayout,
) -> crate::RealtimeAudioOutputContract {
    crate::RealtimeAudioOutputContract {
        sample_rate,
        channel_layout,
        sample_format: crate::RealtimeAudioSampleFormat::F32,
        channel_semantics: crate::RealtimeAudioChannelSemantics::StereoConvention,
        supported_buffer_size: crate::RealtimeAudioSupportedBufferSize::Unknown,
        candidates: crate::RealtimeAudioCandidateCounts {
            enumerated: 1,
            matching_channels: 1,
            matching_sample_rate: 1,
            executable: 1,
        },
    }
}

fn device_evidence(
    contract: crate::RealtimeAudioOutputContract,
) -> crate::RealtimeAudioOutputDeviceEvidence {
    crate::RealtimeAudioOutputDeviceEvidence {
        host_name: "test-host".to_owned(),
        device_id: crate::RealtimeAudioOutputDeviceId::new("test:test-output")
            .expect("test device identity"),
        selection: crate::RealtimeAudioOutputDeviceSelection::SystemDefault,
        access_policy: crate::RealtimeAudioOutputAccessPolicy::Shared,
        share_mode: crate::RealtimeAudioOutputShareMode::Shared,
        exclusive_fallback_reason: None,
        stream_container_bits: None,
        stream_valid_bits: None,
        stream_sample_rate: contract.sample_rate,
        buffer_frames: None,
        period_100ns: None,
        was_system_default: true,
        device_name: Some("test-output".to_owned()),
        device_name_error: None,
        contract,
    }
}

#[derive(Default)]
pub(super) struct FakeOutputState {
    events: VecDeque<RealtimeAudioOutputEvent>,
    snapshot: Option<RealtimeAudioOutputSnapshot>,
    channel_layout: AudioChannelLayout,
    queued_frames: usize,
    captured_pcm: Option<Vec<f32>>,
    callback_on_buffer_query: Option<RealtimeAudioOutputSnapshot>,
    reject_enqueue: bool,
    quiescence_revision: u64,
    confirmed_quiescence_revision: u64,
    auto_confirm_quiescence: bool,
    #[cfg(feature = "validation")]
    controlled_recycle_requests: Vec<u64>,
}

#[derive(Default)]
struct FakeOutputControl {
    shutdown_signal: Option<Arc<AtomicBool>>,
    shutdown_started: Option<Arc<AtomicBool>>,
    shutdown_release: Option<Arc<AtomicBool>>,
    shutdown_panic_payload_dropped: Option<Arc<AtomicBool>>,
    shutdown_evidence: Option<RealtimeAudioOutputShutdownEvidence>,
    drop_started: Option<Arc<AtomicBool>>,
    drop_release: Option<Arc<AtomicBool>>,
    drop_finished: Option<Arc<AtomicBool>>,
}

pub(super) struct FakeOutput {
    state: Arc<Mutex<FakeOutputState>>,
    control: FakeOutputControl,
}

impl AudioOutputAdapter for FakeOutput {
    fn shutdown_signal(&self) -> Option<Arc<AtomicBool>> {
        self.control.shutdown_signal.as_ref().map(Arc::clone)
    }

    fn poll(&mut self) -> Option<RealtimeAudioOutputEvent> {
        self.state.lock().events.pop_front()
    }

    fn enqueue(&mut self, buffer: &AudioBuffer) -> Result<(), RealtimeAudioOutputEnqueueError> {
        let mut state = self.state.lock();
        let snapshot = state.snapshot.ok_or(RealtimeAudioOutputEnqueueError::OutputUnavailable)?;
        if buffer.sample_rate != snapshot.contract.sample_rate {
            return Err(RealtimeAudioOutputEnqueueError::SampleRateMismatch {
                expected: snapshot.contract.sample_rate,
                actual: buffer.sample_rate,
            });
        }
        if buffer.channel_layout != state.channel_layout {
            return Err(RealtimeAudioOutputEnqueueError::ChannelLayoutMismatch {
                expected: state.channel_layout,
                actual: buffer.channel_layout,
            });
        }
        if state.reject_enqueue {
            return Err(RealtimeAudioOutputEnqueueError::InsufficientCapacity {
                required_samples: buffer.samples.len(),
                available_samples: 0,
            });
        }
        state.queued_frames = state.queued_frames.saturating_add(buffer.frame_count());
        if let Some(capture) = &mut state.captured_pcm {
            capture.extend_from_slice(&buffer.samples);
        }
        let queued_frames = state.queued_frames;
        if let Some(snapshot) = state.snapshot.as_mut() {
            snapshot.buffered_frames = queued_frames;
        }
        Ok(())
    }

    fn clear(&mut self) {
        let mut state = self.state.lock();
        state.queued_frames = 0;
        if let Some(capture) = &mut state.captured_pcm {
            capture.clear();
        }
        if let Some(snapshot) = state.snapshot.as_mut() {
            snapshot.buffered_frames = 0;
        }
    }

    fn validate_deactivation(&self) -> Result<(), RealtimeAudioOutputControlError> {
        let state = self.state.lock();
        if state.snapshot.is_some_and(|snapshot| snapshot.active)
            && state.quiescence_revision == u64::MAX
        {
            return Err(
                RealtimeAudioOutputControlError::QuiescenceRevisionExhausted {
                    stream_generation: state
                        .snapshot
                        .map_or(0, |snapshot| snapshot.stream_generation),
                },
            );
        }
        Ok(())
    }

    fn deactivate(
        &self,
    ) -> Result<Option<RealtimeAudioOutputQuiescenceToken>, RealtimeAudioOutputControlError> {
        let mut state = self.state.lock();
        let Some(snapshot) = state.snapshot else {
            return Ok(None);
        };
        if snapshot.active {
            state.quiescence_revision = state.quiescence_revision.checked_add(1).ok_or(
                RealtimeAudioOutputControlError::QuiescenceRevisionExhausted {
                    stream_generation: snapshot.stream_generation,
                },
            )?;
            if let Some(snapshot) = state.snapshot.as_mut() {
                snapshot.active = false;
            }
        }
        let revision = state.quiescence_revision;
        if state.auto_confirm_quiescence {
            state.confirmed_quiescence_revision = revision;
        }
        Ok(Some(RealtimeAudioOutputQuiescenceToken {
            stream_generation: snapshot.stream_generation,
            revision,
        }))
    }

    fn is_quiescent(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
    ) -> Result<bool, RealtimeAudioOutputControlError> {
        let state = self.state.lock();
        let snapshot = state.snapshot.ok_or(RealtimeAudioOutputControlError::OutputUnavailable)?;
        if snapshot.stream_generation != token.stream_generation {
            return Err(RealtimeAudioOutputControlError::StreamGenerationMismatch {
                token_generation: token.stream_generation,
                current_generation: snapshot.stream_generation,
            });
        }
        if state.quiescence_revision != token.revision {
            return Err(
                RealtimeAudioOutputControlError::QuiescenceRevisionMismatch {
                    token_revision: token.revision,
                    current_revision: state.quiescence_revision,
                },
            );
        }
        Ok(state.confirmed_quiescence_revision >= token.revision)
    }

    fn activate_after_discard(
        &self,
        token: RealtimeAudioOutputQuiescenceToken,
        activation: RealtimeAudioOutputActivation,
    ) -> Result<RealtimeAudioOutputActivationOutcome, RealtimeAudioOutputControlError> {
        if !self.is_quiescent(token)? {
            return Err(RealtimeAudioOutputControlError::CallbackNotQuiescent {
                revision: token.revision,
            });
        }
        let mut state = self.state.lock();
        if state
            .snapshot
            .is_some_and(|s| s.callback_count != activation.observed_callback_count)
        {
            return Ok(RealtimeAudioOutputActivationOutcome::CallbackAdvanced {
                discarded_frames: activation.discarded_frames,
            });
        }
        let frames = activation
            .discard_through
            .checked_sub(activation.discarded_frames)
            .ok_or(crate::RealtimeAudioOutputControlError::SampleCoordinateOverflow)?;
        if frames > state.queued_frames {
            return Err(
                RealtimeAudioOutputControlError::InsufficientBufferedFrames {
                    requested_frames: frames,
                    buffered_frames: state.queued_frames,
                },
            );
        }
        state.queued_frames -= frames;
        let queued_frames = state.queued_frames;
        if let Some(snapshot) = state.snapshot.as_mut() {
            snapshot.active = true;
            snapshot.active_callback_consumed_frames = 0;
            snapshot.buffered_frames = queued_frames;
        }
        Ok(RealtimeAudioOutputActivationOutcome::Activated)
    }

    fn buffered_frames(&self) -> usize {
        let mut state = self.state.lock();
        if let Some(callback) = state.callback_on_buffer_query.take() {
            state.snapshot = Some(callback);
        }
        state.queued_frames
    }

    fn capacity_frames(&self) -> Option<usize> {
        self.state
            .lock()
            .snapshot
            .and_then(|snapshot| usize::try_from(snapshot.contract.sample_rate).ok())
            .and_then(|sample_rate| sample_rate.checked_mul(2))
    }

    fn snapshot(&self) -> Option<RealtimeAudioOutputSnapshot> {
        self.state.lock().snapshot
    }

    fn shutdown_and_wait(&mut self) -> RealtimeAudioOutputShutdownEvidence {
        if let Some(started) = &self.control.shutdown_started {
            started.store(true, Ordering::Release);
        }
        if let Some(release) = &self.control.shutdown_release {
            while !release.load(Ordering::Acquire) {
                thread::yield_now();
            }
        }
        if let Some(dropped) = self.control.shutdown_panic_payload_dropped.take() {
            std::panic::panic_any(DropProbe { dropped });
        }
        self.control
            .shutdown_evidence
            .take()
            .unwrap_or_else(RealtimeAudioOutputShutdownEvidence::no_worker_owner)
    }

    #[cfg(feature = "validation")]
    fn request_controlled_recycle(
        &self,
        expected_stream_generation: u64,
    ) -> Result<(), AudioPlaybackValidationError> {
        let mut state = self.state.lock();
        let current = state
            .snapshot
            .ok_or(AudioPlaybackValidationError::OutputUnavailable)?
            .stream_generation;
        if current != expected_stream_generation {
            return Err(AudioPlaybackValidationError::StreamGenerationMismatch {
                expected: expected_stream_generation,
                actual: current,
            });
        }
        state.controlled_recycle_requests.push(expected_stream_generation);
        Ok(())
    }
}

impl Drop for FakeOutput {
    fn drop(&mut self) {
        if let Some(started) = &self.control.drop_started {
            started.store(true, Ordering::Release);
        }
        if let Some(release) = &self.control.drop_release {
            while !release.load(Ordering::Acquire) {
                thread::yield_now();
            }
        }
        if let Some(finished) = &self.control.drop_finished {
            finished.store(true, Ordering::Release);
        }
    }
}

struct RecordingRenderer {
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
    wrong_frame_count: bool,
}

struct GateRenderer {
    entered: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    canceled: Arc<AtomicBool>,
}

struct DetachedPanicRenderer {
    entered: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    payload_dropped: Arc<AtomicBool>,
}

struct FailOnceStatefulRenderer {
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
    failed: AtomicBool,
}

struct StatefulRecordingRenderer {
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
}

struct AlwaysFailStatefulRenderer {
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
}

struct DropTrackingRenderer {
    dropped: Arc<AtomicBool>,
}

#[derive(Debug)]
struct BlockingRenderError {
    drop_started: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
}

impl fmt::Display for BlockingRenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("blocking render error")
    }
}

impl std::error::Error for BlockingRenderError {}

impl Drop for BlockingRenderError {
    fn drop(&mut self) {
        self.drop_started.store(true, Ordering::Release);
        while !self.release.load(Ordering::Acquire) {
            thread::yield_now();
        }
    }
}

impl Drop for DropTrackingRenderer {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

impl AudioPcmRenderer for DropTrackingRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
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

impl AudioPcmRenderer for GateRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.entered.store(true, Ordering::Release);
        while !self.released.load(Ordering::Acquire) {
            if cancellation.is_canceled() {
                self.canceled.store(true, Ordering::Release);
                break;
            }
            thread::yield_now();
        }
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
}

impl AudioPcmRenderer for DetachedPanicRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        _request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.entered.store(true, Ordering::Release);
        while !self.released.load(Ordering::Acquire) {
            thread::yield_now();
        }
        std::panic::panic_any(DropProbe { dropped: Arc::clone(&self.payload_dropped) });
    }
}

impl AudioPcmRenderer for RecordingRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        let frames = if self.wrong_frame_count {
            request.frame_count.saturating_sub(1)
        } else {
            request.frame_count
        };
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            frames,
        )))
    }
}

impl AudioPcmRenderer for FailOnceStatefulRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        if matches!(request.continuity, AudioPcmContinuity::Continue(_))
            && !self.failed.swap(true, Ordering::AcqRel)
        {
            return Err(mondrian_core::MondrianError::DecodeFailed {
                asset_id: "stateful-test".to_owned(),
                reason: "injected continuation failure".to_owned(),
            });
        }
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
}

impl AudioPcmRenderer for StatefulRecordingRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
}

impl AudioPcmRenderer for AlwaysFailStatefulRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        Err(mondrian_core::MondrianError::DecodeFailed {
            asset_id: "persistent-stateful-test".to_owned(),
            reason: "injected persistent failure".to_owned(),
        })
    }
}

struct DeferredTrackingRenderer {
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
    dropped: Arc<AtomicBool>,
    notice: mondrian_core::NativeAudioReprepareNotice,
}

impl Drop for DeferredTrackingRenderer {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

impl AudioPcmRenderer for DeferredTrackingRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        Ok(AudioPcmRenderOutcome::DeferredForReprepare(self.notice))
    }
}

#[test]
fn native_reprepare_deferral_retains_owner_without_fault_or_silence() {
    let (output, output_state) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).expect("render worker");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicBool::new(false));
    let notice = mondrian_core::NativeAudioReprepareNotice {
        instance_id: mondrian_core::AudioProcessorInstanceId::new(),
        request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
    };
    let renderer: Arc<dyn AudioPcmRenderer> = Arc::new(DeferredTrackingRenderer {
        requests: Arc::clone(&requests),
        dropped: Arc::clone(&dropped),
        notice,
    });
    let retained = Arc::downgrade(&renderer);
    playback
        .prepare(
            sample_position(0),
            renderer,
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("accepted owner");
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed = Vec::new();
    while Instant::now() < deadline {
        let poll = playback.poll(AudioPlaybackMode::Consume, sample_position(0)).expect("poll");
        observed.extend(poll.events);
        if poll.snapshot.state == AudioPlaybackState::RepreparePending {
            break;
        }
        thread::yield_now();
    }
    let pending = playback.snapshot(AudioPlaybackMode::Consume);
    assert_eq!(pending.state, AudioPlaybackState::RepreparePending);
    assert_eq!(pending.render_substitution_count, 0);
    assert_eq!(pending.render_generation_recovery_count, 0);
    assert_eq!(playback.consecutive_render_generation_failures, 0);
    assert_eq!(output_state.lock().queued_frames, 0);
    assert!(pending.output.is_none_or(|snapshot| !snapshot.active));
    assert!(retained.upgrade().is_some());
    assert!(!dropped.load(Ordering::Acquire));
    let actual = observed
        .iter()
        .filter_map(|event| match event {
            AudioPlaybackEvent::NativeReprepareRequired {
                previous_generation,
                pending_generation,
                notice: actual,
                ..
            } => Some((*previous_generation, *pending_generation, *actual)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0].1, actual[0].0 + 1);
    assert_eq!(actual[0].2, notice);
    assert!(!observed.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::RenderGenerationInvalidated { .. }
            | AudioPlaybackEvent::RenderSubstitutedWithSilence { .. }
    )));
    for _ in 0..8 {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("retained poll");
        assert_eq!(poll.snapshot.generation, pending.generation);
        assert!(poll
            .events
            .iter()
            .all(|event| !matches!(event, AudioPlaybackEvent::NativeReprepareRequired { .. })));
    }
    assert!(requests
        .lock()
        .iter()
        .all(|request| request.continuity.generation().get() != pending.generation));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_generation_recovery_count,
        0
    );

    // Explicitly installing a newly prepared source is the legal escape;
    // no fresh Enter is automatically sent to the old pending source.
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("new canonical owner");
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).state,
        AudioPlaybackState::Active
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        0
    );
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "actual Windows production producer MMCSS entry/render/restore"]
fn scheduling_actual_playback_producer_enters_before_render_and_restores_after_join() {
    struct ActualThreadRenderer(Arc<std::sync::atomic::AtomicU32>);
    impl AudioPcmRenderer for ActualThreadRenderer {
        fn bind_native_child_settlement(
            &self,
            registrar: &mondrian_core::NativeChildSettlementRegistrar,
        ) -> Result<(), mondrian_core::NativeChildSettlementError> {
            // This portable test adapter owns only the host fields declared here.
            let _ = registrar;
            Ok(())
        }
        fn render(
            &self,
            request: AudioPcmRenderRequest,
            _cancellation: &ExecutionCancellationToken,
        ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
            // SAFETY: documented current physical thread identity query.
            let current = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            self.0.store(current, Ordering::Release);
            Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
                request.sample_rate,
                request.channel_layout,
                request.frame_count,
            )))
        }
    }
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("actual producer admission");
    let AudioPlaybackProducerScheduling::Active(entry) = playback.producer_scheduling() else {
        panic!("actual Windows producer did not admit its scheduling role");
    };
    assert_eq!(entry.role(), RealtimeAudioThreadRole::PlaybackProducer);
    assert_eq!(
        entry.task(),
        mondrian_audio_scheduling::RealtimeAudioTask::Audio
    );
    assert_eq!(entry.relative_priority(), Some(0));
    // SAFETY: the UI/test owner queries its own physical identity.
    assert_ne!(entry.native_thread_id(), unsafe {
        windows_sys::Win32::System::Threading::GetCurrentThreadId()
    });
    let observed = Arc::new(std::sync::atomic::AtomicU32::new(0));
    playback
        .prepare(
            sample_position(0),
            Arc::new(ActualThreadRenderer(Arc::clone(&observed))),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("canonical source");
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(observed.load(Ordering::Acquire), entry.native_thread_id());
    let queue = Arc::clone(&playback.render_queue);
    assert!(playback.shutdown_and_wait().all_workers_terminated());
    let AudioPlaybackProducerScheduling::Restored(exit) = *queue.scheduling.lock() else {
        panic!("successful shutdown must have native restore evidence");
    };
    assert_eq!(exit.registration(), entry);
}

#[test]
fn scheduling_playback_projects_closed_native_admission_refusal_without_leaking_foreign_owner() {
    let (output, _) = fake_output();
    let result = AudioPlayback::with_output_and_spawner(test_config(), output, |_, _, _| {
        Err(io::Error::other(
            AudioThreadSchedulingError::RegistrationRefused { code: 1062 },
        ))
    });
    assert!(matches!(
        result,
        Err(AudioPlaybackCreateError::ProducerScheduling(
            AudioThreadSchedulingError::RegistrationRefused { code: 1062 }
        ))
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn scheduling_playback_posix_scope_exposes_inherited_policy_and_confirms_exit() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("native producer scope");
    let AudioPlaybackProducerScheduling::Active(entry) = playback.producer_scheduling() else {
        panic!("producer did not expose its actual POSIX scope");
    };
    assert_eq!(entry.role(), RealtimeAudioThreadRole::PlaybackProducer);
    assert_ne!(entry.native_thread_id(), 0);
    assert!(matches!(
        entry.scheduling(),
        mondrian_audio_scheduling::NativeAudioThreadScheduling::PosixInherited { .. }
    ));
    assert_eq!(entry.task_index(), None);
    assert_eq!(entry.relative_priority(), None);
    let queue = Arc::clone(&playback.render_queue);
    assert!(playback.shutdown_and_wait().all_workers_terminated());
    let AudioPlaybackProducerScheduling::Restored(exit) = *queue.scheduling.lock() else {
        panic!("shutdown did not confirm the original POSIX scope exit");
    };
    assert_eq!(exit.registration(), entry);
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
#[test]
fn scheduling_playback_ordinary_platform_remains_usable_without_rt_admission_claim() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("ordinary platform producer");
    assert_eq!(
        playback.producer_scheduling(),
        AudioPlaybackProducerScheduling::OrdinaryPlatform { platform: std::env::consts::OS }
    );
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

fn test_config() -> AudioPlaybackConfig {
    AudioPlaybackConfig {
        sample_rate: 1_000,
        channel_layout: AudioChannelLayout::Stereo,
        chunk_frames: 10,
        preroll_frames: 20,
        high_watermark_frames: 30,
        max_in_flight: 3,
        underrun_recovery_threshold_frames: 10,
        max_consecutive_render_recoveries: 3,
    }
}

fn playback_with_buffered_frames(
    buffered_frames: usize,
) -> (AudioPlayback, Arc<Mutex<FakeOutputState>>) {
    let (output, state) = fake_output();
    {
        let mut output = state.lock();
        output.events.clear();
        output.queued_frames = buffered_frames;
        output.snapshot.as_mut().expect("fake output snapshot").buffered_frames = buffered_frames;
    }
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    (playback, state)
}

#[test]
fn pcm_admission_rejects_when_less_than_one_complete_chunk_remains() {
    let (playback, _) = playback_with_buffered_frames(21);

    assert!(
        playback.available_pcm_frames(playback.config.high_watermark_frames)
            < playback.config.chunk_frames
    );
}

#[test]
fn pcm_admission_accepts_exactly_one_remaining_chunk() {
    let (playback, _) = playback_with_buffered_frames(20);

    assert_eq!(
        playback.available_pcm_frames(playback.config.high_watermark_frames),
        playback.config.chunk_frames
    );
}

#[test]
fn pcm_admission_reserves_existing_in_flight_chunks() {
    let (mut playback, state) = playback_with_buffered_frames(10);
    playback.in_flight = 1;
    playback.in_flight_frames = playback.config.chunk_frames;
    assert_eq!(
        playback.available_pcm_frames(playback.config.high_watermark_frames),
        playback.config.chunk_frames
    );

    {
        let mut output = state.lock();
        output.queued_frames = 11;
        output.snapshot.as_mut().expect("fake output snapshot").buffered_frames = 11;
    }
    assert!(
        playback.available_pcm_frames(playback.config.high_watermark_frames)
            < playback.config.chunk_frames
    );
}

#[test]
fn rendered_buffer_requires_the_exact_requested_semantic_layout() {
    let request = AudioPcmRenderRequest {
        transport_activity: None,
        loop_position: None,
        start_sample: 0,
        frame_count: 10,
        sample_rate: 1_000,
        channel_layout: AudioChannelLayout::Stereo,
        continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(1)),
    };
    let result = validate_rendered_buffer(
        request,
        RenderCompletionResult::Rendered(AudioBuffer::silent(
            request.sample_rate,
            AudioChannelLayout::Mono,
            request.frame_count,
        )),
    );

    let error = result.expect_err("a different semantic layout must fail closed");
    assert!(error.contains("Mono"));
    assert!(error.contains("Stereo"));
}

#[test]
fn rendered_buffer_rejects_a_partial_interleaved_frame() {
    let request = AudioPcmRenderRequest {
        transport_activity: None,
        loop_position: None,
        start_sample: 0,
        frame_count: 10,
        sample_rate: 1_000,
        channel_layout: AudioChannelLayout::Stereo,
        continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(1)),
    };
    let result = validate_rendered_buffer(
        request,
        RenderCompletionResult::Rendered(AudioBuffer {
            samples: vec![0.0; 21],
            sample_rate: request.sample_rate,
            channel_layout: request.channel_layout,
        }),
    );

    let error = result.expect_err("partial stereo frame must fail closed");
    assert!(error.contains("21"));
    assert!(error.contains("20"));
}

pub(super) fn fake_output() -> (Box<dyn AudioOutputAdapter>, Arc<Mutex<FakeOutputState>>) {
    fake_output_with_control(FakeOutputControl::default())
}

fn fake_output_with_control(
    control: FakeOutputControl,
) -> (Box<dyn AudioOutputAdapter>, Arc<Mutex<FakeOutputState>>) {
    let contract = output_contract(1_000, AudioChannelLayout::Stereo);
    let snapshot = RealtimeAudioOutputSnapshot {
        captured_at: std::time::Instant::now(),
        stream_generation: 4,
        contract,
        callback_consumed_frames: 0,
        inactive_callback_frames: 0,
        active_callback_consumed_frames: 0,
        active_duration: None,
        callback_count: 1,
        stream_sample_rate: contract.sample_rate,
        stream_underrun_frames: 0,
        last_callback_frames: 10,
        last_callback_playback_delay: Some(Duration::ZERO),
        last_callback_playback_delay_uncertainty: Some(Duration::ZERO),
        last_callback_clock_offset_ns: None,
        last_callback_age: Some(Duration::ZERO),
        buffered_frames: 0,
        stream_failed: false,
        active: false,
    };
    let state = Arc::new(Mutex::new(FakeOutputState {
        events: VecDeque::from([RealtimeAudioOutputEvent::Opened {
            stream_generation: 4,
            evidence: device_evidence(contract),
        }]),
        snapshot: Some(snapshot),
        channel_layout: AudioChannelLayout::Stereo,
        queued_frames: 0,
        captured_pcm: None,
        callback_on_buffer_query: None,
        reject_enqueue: false,
        quiescence_revision: 0,
        confirmed_quiescence_revision: 0,
        auto_confirm_quiescence: true,
        #[cfg(feature = "validation")]
        controlled_recycle_requests: Vec::new(),
    }));
    (
        Box::new(FakeOutput { state: Arc::clone(&state), control }),
        state,
    )
}

fn poll_until_settled(
    playback: &mut AudioPlayback,
    position: AudioSamplePosition,
) -> Vec<AudioPlaybackEvent> {
    poll_until_settled_in_mode(playback, position, AudioPlaybackMode::Consume)
}

fn poll_until_settled_in_mode(
    playback: &mut AudioPlayback,
    position: AudioSamplePosition,
    mode: AudioPlaybackMode,
) -> Vec<AudioPlaybackEvent> {
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let poll = playback.poll(mode, position).expect("valid Audio Playback poll");
        events.extend(poll.events);
        if poll.snapshot.in_flight == 0
            && poll.snapshot.output.is_some_and(|output| {
                output.buffered_frames >= playback.config.high_watermark_frames
            })
        {
            return events;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("audio render worker did not settle");
}

fn sample_position(sample: i64) -> AudioSamplePosition {
    AudioSamplePosition::new(
        sample,
        AudioSampleRate::new(1_000).expect("test sample rate"),
    )
}

#[test]
fn pcm_loop_splits_real_output_windows_without_restarting_the_generation() {
    use mondrian_core::{AudioSampleLoop, TimelineTime, TimelineTimeRange};

    struct PositionRenderer(Arc<Mutex<Vec<AudioPcmRenderRequest>>>);
    impl AudioPcmRenderer for PositionRenderer {
        fn render(
            &self,
            request: AudioPcmRenderRequest,
            _: &ExecutionCancellationToken,
        ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
            self.0.lock().push(request);
            let samples = (0..request.frame_count)
                .flat_map(|offset| [(request.start_sample + offset as i64) as f32; 2])
                .collect();
            Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer {
                samples,
                sample_rate: request.sample_rate,
                channel_layout: request.channel_layout,
            }))
        }
    }

    let anchor = sample_position(12);
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(
            TimelineTime::new(21, 2_000).unwrap(),
            TimelineTime::new(7, 1_000).unwrap(),
        )
        .unwrap(),
        anchor.rate(),
    )
    .unwrap();
    assert_eq!(
        (range.start(), range.end()),
        (sample_position(11), sample_position(18))
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    let config = test_config();
    let (device, observed) = fake_output();
    let stream = observed.lock().snapshot.unwrap().stream_generation;
    observed.lock().captured_pcm = Some(Vec::new());
    let mut playback = AudioPlayback::with_output(config, device).unwrap();
    playback
        .prepare_with_loop(
            anchor,
            Arc::new(PositionRenderer(requests.clone())),
            AudioPcmContinuityModel::GenerationState,
            Some(range),
        )
        .unwrap();
    poll_until_settled(&mut playback, anchor);
    let snapshot = playback.snapshot(AudioPlaybackMode::Consume);
    let output = snapshot.output.unwrap();
    assert!(output.active);
    assert_eq!(output.stream_underrun_frames, 0);
    assert_eq!(output.stream_generation, stream);
    assert_eq!(snapshot.render_generation_recovery_count, 0);
    assert_eq!(snapshot.next_start_sample, 42);
    let expected = (12..18).chain((11..18).cycle()).take(30);
    let capture = observed.lock();
    assert!(capture
        .captured_pcm
        .as_ref()
        .unwrap()
        .iter()
        .copied()
        .eq(expected.flat_map(|sample| [sample as f32; 2])));
    let requests = requests.lock();
    let generation = requests[0].continuity.generation();
    assert_eq!(snapshot.generation, generation.get());
    let output_starts = [12, 18, 25, 32, 39];
    assert_eq!(requests.len(), output_starts.len());
    for (request, output_start_sample) in requests.iter().zip(output_starts) {
        assert_eq!(
            request.loop_position,
            Some(AudioPcmLoopPosition { range, output_start_sample })
        );
        assert_eq!(
            request.start_sample,
            range.project_sample(output_start_sample)
        );
    }
    assert_eq!(
        requests[0].continuity,
        AudioPcmContinuity::Enter(generation)
    );
    assert_eq!(
        requests.iter().skip(1).map(|request| request.continuity).collect::<Vec<_>>(),
        [AudioPcmContinuity::Wrap(generation); 4],
    );
}

#[test]
fn linear_preroll_admits_the_partial_window_needed_for_activation() {
    let mut config = test_config();
    let high = config.high_watermark_frames;
    config.preroll_frames = high;
    let origin = sample_position(0);
    for chunk in [high - 1, high + 1] {
        config.chunk_frames = chunk;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (output, state) = fake_output();
        let mut playback = AudioPlayback::with_output(config, output).unwrap();
        playback
            .prepare(
                origin,
                Arc::new(RecordingRenderer {
                    requests: requests.clone(),
                    wrong_frame_count: false,
                }),
                AudioPcmContinuityModel::GenerationState,
            )
            .unwrap();
        poll_until_settled(&mut playback, origin);
        let device = state.lock();
        assert!(device.snapshot.as_ref().unwrap().active);
        assert_eq!(device.queued_frames, high);
        drop(device);
        let requests = requests.lock();
        assert_eq!(requests.len(), high.div_ceil(chunk));
        let generation = requests[0].continuity.generation();
        for (index, request) in requests.iter().enumerate() {
            assert_eq!(request.start_sample, (index * chunk) as i64);
            assert_eq!(request.frame_count, chunk.min(high - index * chunk));
            assert!(request.loop_position.is_none());
            assert_eq!(
                request.continuity,
                if index == 0 {
                    AudioPcmContinuity::Enter(generation)
                } else {
                    AudioPcmContinuity::Continue(generation)
                }
            );
        }
    }
}

#[test]
fn hidden_preroll_can_fill_the_last_frame_of_the_physical_queue() {
    let (output, state) = fake_output();
    let capacity = output.capacity_frames().unwrap();
    let mut config = test_config();
    config.high_watermark_frames = capacity;
    config.chunk_frames = capacity - 1;
    let skip = capacity - config.preroll_frames;
    let position = sample_position(skip as i64);
    let mut playback = AudioPlayback::with_output(config, output).unwrap();
    playback
        .prepare(
            sample_position(0),
            Arc::new(StatefulRecordingRenderer { requests: Arc::new(Mutex::new(Vec::new())) }),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    poll_until_settled_in_mode(&mut playback, position, AudioPlaybackMode::Preroll);
    assert_eq!(state.lock().queued_frames, capacity);
    let poll = playback.poll(AudioPlaybackMode::Consume, position).unwrap();
    assert_eq!(poll.snapshot.media_anchor, Some(position));
    assert!(poll.snapshot.output.unwrap().active);
    assert_eq!(state.lock().queued_frames, config.preroll_frames);
}

#[test]
fn active_loop_batches_callback_space_but_keeps_required_single_frame_windows() {
    use mondrian_core::{AudioSampleLoop, TimelineTime, TimelineTimeRange};

    let config = test_config();
    let chunk = config.chunk_frames;
    let high = config.high_watermark_frames;
    let origin = sample_position(0);
    // One complete refill and a one-frame tail after initial priming.
    let period = high + chunk + 1;
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(
            TimelineTime::ZERO,
            TimelineTime::new(period as i64, i64::from(config.sample_rate)).unwrap(),
        )
        .unwrap(),
        origin.rate(),
    )
    .unwrap();
    for tight in [false, true] {
        let mut config = test_config();
        if tight {
            config.preroll_frames = high;
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (output, state) = fake_output();
        let mut playback = AudioPlayback::with_output(config, output).unwrap();
        playback
            .prepare_with_loop(
                origin,
                Arc::new(RecordingRenderer {
                    requests: requests.clone(),
                    wrong_frame_count: false,
                }),
                AudioPcmContinuityModel::GenerationState,
                Some(range),
            )
            .unwrap();
        poll_until_settled(&mut playback, origin);
        let primed = requests.lock().len();
        let consume = |frames: usize| {
            let mut device = state.lock();
            device.queued_frames -= frames;
            let queued = device.queued_frames;
            let output = device.snapshot.as_mut().unwrap();
            assert!(output.active);
            output.callback_count += 1;
            output.callback_consumed_frames += frames as u64;
            output.active_callback_consumed_frames += frames as u64;
            output.last_callback_frames = u32::try_from(frames).unwrap();
            output.buffered_frames = queued;
            sample_position(output.active_callback_consumed_frames as i64)
        };
        for _ in 1..chunk {
            let position = consume(1);
            if tight {
                poll_until_settled(&mut playback, position);
            } else {
                let poll = playback.poll(AudioPlaybackMode::Consume, position).unwrap();
                assert_eq!(poll.snapshot.in_flight, 0);
                assert_eq!(poll.snapshot.next_start_sample, high as i64);
            }
        }
        poll_until_settled(&mut playback, consume(1));
        poll_until_settled(&mut playback, consume(1));
        poll_until_settled(&mut playback, consume(chunk));
        let requests = requests.lock();
        let refills = &requests[primed..];
        let before_tail = if tight { chunk } else { 1 };
        assert_eq!(refills.len(), before_tail + 2);
        assert_eq!(refills[0].frame_count, if tight { 1 } else { chunk });
        assert_eq!(refills[before_tail].start_sample, period as i64 - 1);
        assert_eq!(refills[before_tail].frame_count, 1);
        let wrapped = refills.last().unwrap();
        assert_eq!(wrapped.start_sample, 0);
        assert_eq!(wrapped.frame_count, chunk);
        assert_eq!(
            wrapped.continuity,
            AudioPcmContinuity::Wrap(requests[0].continuity.generation())
        );
    }
}

#[test]
fn pcm_loop_retains_every_queued_frame_when_each_window_is_one_sample() {
    use mondrian_core::{AudioSampleLoop, TimelineTime, TimelineTimeRange};

    let (output, _) = fake_output();
    let config = AudioPlaybackConfig { high_watermark_frames: 300, ..test_config() };
    let mut playback = AudioPlayback::with_output(config, output).unwrap();
    let anchor = sample_position(0);
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(
            TimelineTime::ZERO,
            TimelineTime::new(1, i64::from(anchor.rate().hz())).unwrap(),
        )
        .unwrap(),
        anchor.rate(),
    )
    .unwrap();
    playback
        .prepare_with_loop(
            anchor,
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::GenerationState,
            Some(range),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = playback.poll(AudioPlaybackMode::Preroll, anchor).unwrap().snapshot;
        if snapshot.in_flight == 0
            && snapshot
                .output
                .is_some_and(|output| output.buffered_frames == config.high_watermark_frames)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "loop preroll stopped before the watermark"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let owner = playback.renderer.as_ref().unwrap().materialization_id;
    let generation = playback.generation;
    let pending = generation + 1;
    playback.pcm_journal.hold(owner, generation, pending, 0).unwrap();
    let mut retained = 0;
    let evidence = playback
        .pcm_journal
        .visit(owner, pending, anchor, |window| {
            assert_eq!(window.start_sample.sample(), retained);
            assert_eq!(window.pcm.frame_count(), 1);
            retained += 1;
        })
        .unwrap();
    assert_eq!(retained, config.high_watermark_frames as i64);
    assert_eq!(evidence.completed_end.sample(), retained);
}

#[test]
fn headless_adapter_observes_integer_windows_watermark_and_preroll_activation() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(40),
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");

    let events = poll_until_settled(&mut playback, sample_position(40));
    let snapshot = playback.snapshot(AudioPlaybackMode::Consume);

    assert!(events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::DeviceOpened { stream_generation: 4, .. }
    )));
    let requests = requests.lock();
    assert!(requests.iter().all(|request| {
        request.transport_activity == Some(mondrian_core::TimelineTransportActivity::Playing)
    }));
    assert_eq!(
        requests.iter().map(|request| request.start_sample).collect::<Vec<_>>(),
        vec![40, 50, 60]
    );
    let generation = AudioPcmRenderGeneration::new(snapshot.generation);
    assert_eq!(
        requests.iter().map(|request| request.continuity).collect::<Vec<_>>(),
        vec![
            AudioPcmContinuity::Enter(generation),
            AudioPcmContinuity::Continue(generation),
            AudioPcmContinuity::Continue(generation),
        ]
    );
    assert_eq!(snapshot.state, AudioPlaybackState::Active);
    assert!(snapshot.activation_preroll_satisfied);
    assert_eq!(snapshot.media_anchor, Some(sample_position(40)));
}

#[test]
fn first_device_open_preserves_the_prepared_history_for_stateful_pcm() {
    let origin = sample_position(40);
    let clock = sample_position(origin.sample() + test_config().chunk_frames as i64);
    for (model, expected) in [
        (AudioPcmContinuityModel::IndependentWindows, clock),
        (AudioPcmContinuityModel::GenerationState, origin),
        (
            AudioPcmContinuityModel::GenerationStateFromOrigin(origin),
            origin,
        ),
    ] {
        let (output, _) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        playback
            .prepare(
                origin,
                Arc::new(RecordingRenderer {
                    requests: Arc::clone(&requests),
                    wrong_frame_count: false,
                }),
                model,
            )
            .unwrap();

        let events = poll_until_settled_in_mode(&mut playback, clock, AudioPlaybackMode::Preroll);
        assert!(events
            .iter()
            .any(|event| matches!(event, AudioPlaybackEvent::DeviceOpened { .. })));
        let preroll = playback.snapshot(AudioPlaybackMode::Preroll);
        assert!(!preroll.output.unwrap().active);
        let requests = requests.lock();
        let first = requests.first().expect("new stream submitted a PCM entry");
        assert_eq!(first.start_sample, expected.sample());
        assert!(matches!(first.continuity, AudioPcmContinuity::Enter(_)));
        assert!(requests.windows(2).all(|pair| {
            pair[1].start_sample == pair[0].start_sample + pair[0].frame_count as i64
        }));
        drop(requests);
        poll_until_settled(&mut playback, clock);
        let active = playback.snapshot(AudioPlaybackMode::Consume);
        assert_eq!(active.state, AudioPlaybackState::Active);
        assert_eq!(active.media_anchor, Some(clock));
    }
}

#[test]
fn preroll_fills_pcm_without_consuming_or_resetting_generation() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");

    let events = poll_until_settled_in_mode(
        &mut playback,
        sample_position(0),
        AudioPlaybackMode::Preroll,
    );
    let primed = playback.snapshot(AudioPlaybackMode::Preroll);
    let primed_generation = primed.generation;
    let primed_frames = state.lock().queued_frames;

    assert!(events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::DeviceOpened { stream_generation: 4, .. }
    )));
    assert_eq!(primed.state, AudioPlaybackState::Prerolling);
    assert!(primed.activation_preroll_satisfied);
    assert!(primed.output.is_some_and(|output| !output.active));
    assert_eq!(primed_frames, 30);
    let prepared_requests = requests.lock().clone();
    assert_eq!(prepared_requests.len(), 3);
    assert!(prepared_requests.iter().all(|request| {
        request.transport_activity == Some(mondrian_core::TimelineTransportActivity::Playing)
    }));

    let activated = playback
        .poll(AudioPlaybackMode::Consume, sample_position(0))
        .expect("valid Audio Playback poll")
        .snapshot;

    assert_eq!(activated.generation, primed_generation);
    assert_eq!(activated.state, AudioPlaybackState::Active);
    assert!(activated.output.is_some_and(|output| output.active));
    assert_eq!(state.lock().queued_frames, primed_frames);
    assert_eq!(
        *requests.lock(),
        prepared_requests,
        "activation reuses PCM rendered for Playing"
    );
}

#[test]
fn malformed_render_keeps_media_duration_with_silence_and_evidence() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: true,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");

    let events = poll_until_settled(&mut playback, sample_position(0));

    assert_eq!(state.lock().queued_frames, 30);
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        3
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                AudioPlaybackEvent::RenderSubstitutedWithSilence { .. }
            ))
            .count(),
        3
    );
}

#[test]
fn complete_output_enqueue_rejection_invalidates_the_generation() {
    let (output, state) = fake_output();
    state.lock().reject_enqueue = true;
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    let initial_generation = playback.snapshot(AudioPlaybackMode::Consume).generation;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut invalidation = None;
    while Instant::now() < deadline && invalidation.is_none() {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("preflighted poll");
        invalidation = poll.events.into_iter().find(|event| {
            matches!(
                event,
                AudioPlaybackEvent::RenderGenerationInvalidated { .. }
            )
        });
        thread::sleep(Duration::from_millis(1));
    }

    assert!(matches!(
        invalidation,
        Some(AudioPlaybackEvent::RenderGenerationInvalidated {
            disposition: AudioRenderRecoveryDisposition::Reprime,
            ..
        })
    ));
    assert!(playback.snapshot(AudioPlaybackMode::Consume).generation > initial_generation);
    assert_eq!(state.lock().queued_frames, 0);
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        0
    );
}

#[test]
fn stateful_render_failure_invalidates_generation_and_reenters_at_authority() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(0),
            Arc::new(FailOnceStatefulRenderer {
                requests: Arc::clone(&requests),
                failed: AtomicBool::new(false),
            }),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("valid audio anchor");
    let authority = sample_position(5);

    let events = poll_until_settled(&mut playback, authority);
    let snapshot = playback.snapshot(AudioPlaybackMode::Consume);

    assert_eq!(state.lock().queued_frames, 30);
    assert_eq!(snapshot.render_substitution_count, 0);
    assert_eq!(snapshot.render_generation_recovery_count, 1);
    let recovery = events.iter().find_map(|event| match event {
        AudioPlaybackEvent::RenderGenerationInvalidated {
            failed_generation,
            restart_generation,
            failed_start_sample,
            restart_anchor,
            disposition,
            ..
        } => Some((
            *failed_generation,
            *restart_generation,
            *failed_start_sample,
            *restart_anchor,
            *disposition,
        )),
        _ => None,
    });
    let (failed_generation, restart_generation, failed_start_sample, restart_anchor, disposition) =
        recovery.expect("stateful recovery evidence");
    assert_ne!(failed_generation, restart_generation);
    assert_eq!(restart_generation, snapshot.generation);
    assert_eq!(failed_start_sample, test_config().chunk_frames as i64);
    assert_eq!(restart_anchor, authority);
    assert_eq!(disposition, AudioRenderRecoveryDisposition::Reprime);

    let current = requests
        .lock()
        .iter()
        .filter(|request| request.continuity.generation().get() == restart_generation)
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(
        current.iter().map(|request| request.start_sample).collect::<Vec<_>>(),
        vec![5, 15, 25]
    );
    let generation = AudioPcmRenderGeneration::new(restart_generation);
    assert_eq!(
        current.iter().map(|request| request.continuity).collect::<Vec<_>>(),
        vec![
            AudioPcmContinuity::Enter(generation),
            AudioPcmContinuity::Continue(generation),
            AudioPcmContinuity::Continue(generation),
        ]
    );
}

#[test]
fn persistent_stateful_failure_exhausts_bounded_generation_recovery() {
    for (continuity_model, authority) in [
        (AudioPcmContinuityModel::GenerationState, sample_position(5)),
        (
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
            sample_position(0),
        ),
    ] {
        let (output, state) = fake_output();
        let mut config = test_config();
        config.max_consecutive_render_recoveries = 2;
        let mut playback =
            AudioPlayback::with_output(config, output).expect("spawn test render worker");
        let requests = Arc::new(Mutex::new(Vec::new()));
        playback
            .prepare(
                sample_position(0),
                Arc::new(AlwaysFailStatefulRenderer { requests: Arc::clone(&requests) }),
                continuity_model,
            )
            .expect("valid audio anchor");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            let poll = playback
                .poll(AudioPlaybackMode::Consume, authority)
                .expect("valid Audio Playback poll");
            events.extend(poll.events);
            if poll.snapshot.state == AudioPlaybackState::RenderBlocked {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }

        let blocked = playback.snapshot(AudioPlaybackMode::Consume);
        assert_eq!(blocked.state, AudioPlaybackState::RenderBlocked);
        assert_eq!(blocked.render_generation_recovery_count, 2);
        assert_eq!(blocked.render_substitution_count, 0);
        assert_eq!(state.lock().queued_frames, 0);
        assert_eq!(
            events
                .iter()
                .filter_map(|event| match event {
                    AudioPlaybackEvent::RenderGenerationInvalidated { disposition, .. } => {
                        Some(*disposition)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![
                AudioRenderRecoveryDisposition::Reprime,
                AudioRenderRecoveryDisposition::Blocked,
            ]
        );
        assert_eq!(
            requests
                .lock()
                .iter()
                .filter(|request| matches!(request.continuity, AudioPcmContinuity::Enter(_)))
                .count(),
            2
        );
    }
}

#[test]
fn invalid_policy_is_rejected_at_the_interface() {
    let mut config = test_config();
    config.preroll_frames = 31;
    assert!(matches!(
        AudioPlayback::new(config),
        Err(AudioPlaybackCreateError::InvalidConfig(
            AudioPlaybackConfigError::PrerollExceedsHighWatermark
        ))
    ));
    let mut config = test_config();
    config.max_consecutive_render_recoveries = 0;
    assert!(matches!(
        AudioPlayback::new(config),
        Err(AudioPlaybackCreateError::InvalidConfig(
            AudioPlaybackConfigError::ZeroValue
        ))
    ));
    let mut config = test_config();
    config.sample_rate = 10;
    config.high_watermark_frames = 21;
    assert!(matches!(
        AudioPlayback::new(config),
        Err(AudioPlaybackCreateError::InvalidConfig(
            AudioPlaybackConfigError::ExceedsOutputCapacity
        ))
    ));
}

#[test]
fn retirement_capacity_includes_reserved_native_work_and_renderer_owner() {
    let mut config = test_config();
    config.max_in_flight = MAX_RETIRED_RENDER_OWNERS - MAX_PENDING_NATIVE_WORK - 1;
    assert_eq!(validate_config(config), Ok(()));

    config.max_in_flight = MAX_RETIRED_RENDER_OWNERS - MAX_PENDING_NATIVE_WORK;
    assert_eq!(
        validate_config(config),
        Err(AudioPlaybackConfigError::ExceedsRetirementCapacity)
    );
}

#[test]
fn stopped_retirement_queue_faults_and_never_drops_renderer_on_caller() {
    let faulted = Arc::new(AtomicBool::new(false));
    let queue = RenderOwnerRetirementQueue::new(Arc::clone(&faulted));
    let tracker = ForeignOwnerRetirementTracker::default();
    let dropped = Arc::new(AtomicBool::new(false));
    queue.stop();

    enqueue_retired_render_owners(
        &queue,
        &tracker,
        RetiredRenderOwners {
            pending: VecDeque::new(),
            renderers: VecDeque::from([Arc::new(DropTrackingRenderer {
                dropped: Arc::clone(&dropped),
            }) as Arc<dyn AudioPcmRenderer>]),
            errors: VecDeque::new(),
            native_author_requests: VecDeque::new(),
        },
    );

    assert!(faulted.load(Ordering::Acquire));
    assert!(!dropped.load(Ordering::Acquire));
    assert_eq!(tracker.snapshot().owner_abandonments, 1);
}

#[test]
fn pcm_completion_wakes_only_the_current_live_subscription_after_enqueue() {
    let config = test_config();
    let (output, _) = fake_output();
    let playback = AudioPlayback::with_output(config, output).unwrap();
    let (sender, receiver) = mpsc::channel();
    let publish = || {
        publish_render_completion(
            &sender,
            RenderCompletion::Pcm(PcmRenderCompletion {
                generation: 1,
                renderer_id: mondrian_core::AudioPcmRendererMaterializationId::new(),
                request: AudioPcmRenderRequest {
                    transport_activity: None,
                    loop_position: None,
                    start_sample: 0,
                    frame_count: 1,
                    sample_rate: config.sample_rate,
                    channel_layout: config.channel_layout,
                    continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(1)),
                },
                allow_window_silence: false,
                result: RenderCompletionResult::Rendered(AudioBuffer::silent(
                    config.sample_rate,
                    config.channel_layout,
                    1,
                )),
            }),
            &playback.render_queue,
        )
    };
    let superseded = Arc::new(WorkRevisionSignal::default());
    let current = Arc::new(WorkRevisionSignal::default());
    let before = current.revision();
    let first_subscription = playback.subscribe_pcm_completions(&superseded);
    let subscription = playback.subscribe_pcm_completions(&current);
    assert!(publish());
    assert!(current.revision() > before);
    assert_eq!(superseded.revision(), before);
    assert!(matches!(receiver.try_recv(), Ok(RenderCompletion::Pcm(_))));
    drop(first_subscription);
    let last = current.revision();
    drop(subscription);
    assert!(publish());
    assert_eq!(current.revision(), last);
    assert!(matches!(receiver.try_recv(), Ok(RenderCompletion::Pcm(_))));

    let _subscription = playback.subscribe_pcm_completions(&current);
    assert!(playback.render_queue.stop().is_empty());
    assert!(!publish());
    assert_eq!(current.revision(), last);
    assert!(receiver.try_recv().is_err());
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn render_completion_stabilizes_foreign_error_without_render_caller_drop() {
    let faulted = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(RenderOwnerRetirementQueue::new(Arc::clone(&faulted)));
    let tracker = Arc::new(ForeignOwnerRetirementTracker::default());
    let terminal = Arc::new(AtomicU8::new(RENDER_WORKER_TERMINAL_UNKNOWN));
    let worker = spawn_render_owner_retirement_worker(
        Arc::clone(&queue),
        Arc::clone(&tracker),
        Arc::clone(&terminal),
        RenderOwnerRetirementLane::General,
    )
    .expect("retirement worker");
    let drop_started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));

    let completion = stabilize_render_result(
        Err(mondrian_core::MondrianError::Other(anyhow::Error::new(
            BlockingRenderError {
                drop_started: Arc::clone(&drop_started),
                release: Arc::clone(&release),
            },
        ))),
        &queue,
        &tracker,
    );

    assert!(matches!(completion, RenderCompletionResult::Failed(_)));
    let deadline = Instant::now() + Duration::from_secs(1);
    while !drop_started.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(drop_started.load(Ordering::Acquire));
    assert!(!faulted.load(Ordering::Acquire));
    release.store(true, Ordering::Release);
    queue.stop();
    worker.join().expect("retirement worker exits");
    assert_eq!(
        terminal.load(Ordering::Acquire),
        RENDER_WORKER_TERMINAL_NORMAL
    );
    assert_eq!(
        tracker.snapshot(),
        ForeignOwnerRetirementEvidence::default()
    );
}

#[test]
fn host_pcm_completions_preserve_foreign_retirement_capacity() {
    let mut config = test_config();
    config.max_in_flight = 250;
    assert_eq!(validate_config(config), Ok(()));
    assert_eq!(
        config.max_in_flight,
        MAX_RETIRED_RENDER_OWNERS - MAX_PENDING_NATIVE_WORK - 1
    );
    let faulted = Arc::new(AtomicBool::new(false));
    let queue = Arc::new(RenderOwnerRetirementQueue::new(Arc::clone(&faulted)));
    let tracker = Arc::new(ForeignOwnerRetirementTracker::default());
    let dropped = Arc::new(AtomicBool::new(false));
    let renderers = (0..config.max_in_flight)
        .map(|_| {
            Arc::new(DropTrackingRenderer { dropped: Arc::clone(&dropped) })
                as Arc<dyn AudioPcmRenderer>
        })
        .collect();
    assert!(queue
        .push(
            RenderOwnerRetirementLane::General,
            RetiredRenderOwners {
                pending: VecDeque::new(),
                renderers,
                errors: VecDeque::new(),
                native_author_requests: VecDeque::new(),
            }
        )
        .is_ok());
    for _ in 0..config.max_in_flight {
        retire_render_completion(
            RenderCompletion::Pcm(PcmRenderCompletion {
                generation: 1,
                renderer_id: mondrian_core::AudioPcmRendererMaterializationId::new(),
                request: AudioPcmRenderRequest {
                    transport_activity: None,
                    loop_position: None,
                    start_sample: 0,
                    frame_count: 1,
                    sample_rate: 1_000,
                    channel_layout: AudioChannelLayout::Stereo,
                    continuity: AudioPcmContinuity::Enter(AudioPcmRenderGeneration::new(1)),
                },
                allow_window_silence: true,
                result: RenderCompletionResult::Rendered(AudioBuffer {
                    samples: vec![0.5, -0.5],
                    sample_rate: 1_000,
                    channel_layout: AudioChannelLayout::Stereo,
                }),
            }),
            &queue,
            &tracker,
        );
    }
    assert_eq!(
        queue.state.lock().pending[RenderOwnerRetirementLane::General as usize].owner_units(),
        250,
        "host PCM completions do not duplicate already-retired renderer units"
    );
    assert!(!faulted.load(Ordering::Acquire));
    assert_eq!(
        tracker.snapshot(),
        ForeignOwnerRetirementEvidence::default()
    );
    enqueue_retired_render_owners(
        &queue,
        &tracker,
        RetiredRenderOwners {
            pending: VecDeque::new(),
            renderers: (250..MAX_RETIRED_RENDER_OWNERS)
                .map(|_| {
                    Arc::new(DropTrackingRenderer { dropped: Arc::clone(&dropped) })
                        as Arc<dyn AudioPcmRenderer>
                })
                .collect(),
            errors: VecDeque::new(),
            native_author_requests: VecDeque::new(),
        },
    );
    assert_eq!(
        queue.state.lock().pending[RenderOwnerRetirementLane::General as usize].owner_units(),
        256,
        "the original foreign-owner capacity is unchanged"
    );
    assert!(!faulted.load(Ordering::Acquire));
    let rejected_dropped = Arc::new(AtomicBool::new(false));
    enqueue_retired_render_owners(
        &queue,
        &tracker,
        RetiredRenderOwners {
            pending: VecDeque::new(),
            renderers: VecDeque::from([Arc::new(DropTrackingRenderer {
                dropped: Arc::clone(&rejected_dropped),
            }) as Arc<dyn AudioPcmRenderer>]),
            errors: VecDeque::new(),
            native_author_requests: VecDeque::new(),
        },
    );
    assert!(
        faulted.load(Ordering::Acquire),
        "257th foreign owner must fail closed"
    );
    assert_eq!(tracker.snapshot().owner_abandonments, 1);
    assert!(
        !dropped.load(Ordering::Acquire),
        "accepted owners remain queued"
    );
    assert!(
        !rejected_dropped.load(Ordering::Acquire),
        "rejected owner is abandoned"
    );
    let terminal = Arc::new(AtomicU8::new(RENDER_WORKER_TERMINAL_UNKNOWN));
    let worker = spawn_render_owner_retirement_worker(
        Arc::clone(&queue),
        Arc::clone(&tracker),
        Arc::clone(&terminal),
        RenderOwnerRetirementLane::General,
    )
    .expect("original retirement worker");
    queue.stop();
    worker.join().expect("original worker drains the accepted batch");
    assert!(dropped.load(Ordering::Acquire));
    assert!(!rejected_dropped.load(Ordering::Acquire));
    assert_eq!(
        terminal.load(Ordering::Acquire),
        RENDER_WORKER_TERMINAL_NORMAL
    );
    assert_eq!(tracker.snapshot().panics, 0);
    assert_eq!(tracker.snapshot().owner_abandonments, 1);
}

#[test]
fn retirement_fault_rejects_prepare_without_mutating_generation() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let generation = playback.generation;
    playback.render_retirement_faulted.store(true, Ordering::Release);

    let result = playback.prepare(
        sample_position(0),
        Arc::new(RecordingRenderer {
            requests: Arc::new(Mutex::new(Vec::new())),
            wrong_frame_count: false,
        }),
        AudioPcmContinuityModel::IndependentWindows,
    );

    assert_eq!(result, Err(AudioPlaybackError::ExecutionUnavailable));
    assert_eq!(playback.generation, generation);
    assert!(playback.renderer.is_none());
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).state,
        AudioPlaybackState::ExecutionUnavailable
    );
}

#[test]
fn explicit_continuity_contract_is_the_single_cached_authority() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("explicit continuity contract is sufficient");

    assert_eq!(
        playback.renderer.as_ref().map(|renderer| renderer.continuity_model),
        Some(AudioPcmContinuityModel::GenerationState)
    );
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

mod entry_origin_controls;

#[test]
fn residual_retirement_owner_forces_top_level_receipt_unresolved() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let dropped = Arc::new(AtomicBool::new(false));
    playback.renderer = Some(PreparedAudioPcmRenderer {
        native_owner_binding_supported: false,
        native_observations_supported: false,
        materialization_id: mondrian_core::AudioPcmRendererMaterializationId::new(),
        owner: Arc::new(DropTrackingRenderer { dropped: Arc::clone(&dropped) }),
        continuity_model: AudioPcmContinuityModel::IndependentWindows,
        loop_range: None,
    });
    playback.render_retirement_queue.stop();

    let evidence = playback.shutdown_and_wait();

    assert!(!dropped.load(Ordering::Acquire));
    assert_eq!(evidence.foreign_owner_abandonments, 1);
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn render_worker_spawn_failure_does_not_construct_audio_playback() {
    let (output, state) = fake_output();
    let result = AudioPlayback::with_output_and_spawner(test_config(), output, |_, _, _| {
        Err(io::Error::other("injected spawn failure"))
    });

    assert!(matches!(
        result,
        Err(AudioPlaybackCreateError::RenderWorkerSpawn(_))
    ));
    assert_eq!(state.lock().events.len(), 1);
}

#[test]
fn render_worker_channel_disconnect_becomes_execution_unavailable_once() {
    let (output, _) = fake_output();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let mut playback = AudioPlayback::with_output_and_spawner(
        test_config(),
        output,
        move |_, completion_tx, terminal| {
            thread::Builder::new()
                .name("mondrian-audio-render-disconnect-test".to_owned())
                .spawn(move || {
                    supervise_render_worker(&terminal, || {
                        drop(completion_tx);
                        release_rx.recv().expect("release injected render worker");
                    });
                })
        },
    )
    .expect("spawn injected render worker");

    let position = sample_position(0);
    let deadline = Instant::now() + Duration::from_secs(2);
    let failure = loop {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, position)
            .expect("valid Audio Playback poll");
        if poll.events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly { .. }
            )
        }) {
            break poll;
        }
        assert!(
            Instant::now() < deadline,
            "render worker exit was not observed"
        );
        thread::yield_now();
    };

    assert_eq!(
        failure.snapshot.state,
        AudioPlaybackState::ExecutionUnavailable
    );
    assert_eq!(failure.snapshot.in_flight, 0);
    assert_eq!(playback.render_queue.state.lock().pending.len(), 0);
    release_tx.send(()).expect("release injected render worker");
    let next = playback
        .poll(AudioPlaybackMode::Consume, position)
        .expect("execution-unavailable poll remains valid");
    assert!(
        next.events.is_empty(),
        "worker failure is published exactly once"
    );
    assert_eq!(
        next.snapshot.state,
        AudioPlaybackState::ExecutionUnavailable
    );
}

#[test]
fn render_worker_panic_fails_closed_instead_of_leaving_phantom_work() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output_and_spawner(test_config(), output, |_, completion_tx, _| {
            thread::Builder::new()
                .name("mondrian-audio-render-panic-test".to_owned())
                .spawn(move || {
                    drop(completion_tx);
                    panic!("injected render worker panic");
                })
        })
        .expect("spawn injected render worker");

    let position = sample_position(0);
    let deadline = Instant::now() + Duration::from_secs(2);
    let failure = loop {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, position)
            .expect("valid Audio Playback poll");
        if poll.events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::RenderWorkerStoppedUnexpectedly { .. }
            )
        }) {
            break poll;
        }
        assert!(
            Instant::now() < deadline,
            "render worker panic was not observed"
        );
        thread::yield_now();
    };

    assert_eq!(
        failure.snapshot.state,
        AudioPlaybackState::ExecutionUnavailable
    );
    assert_eq!(failure.snapshot.in_flight, 0);
    assert_eq!(playback.render_queue.state.lock().pending.len(), 0);
    let evidence = playback.shutdown_and_wait();
    assert_eq!(evidence.render_workers_started, 1);
    assert_eq!(evidence.render_workers_terminated, 1);
    assert_eq!(evidence.render_worker_panics, 1);
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn explicit_shutdown_reclaims_the_owned_render_worker() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence = playback.shutdown_and_wait();

    assert_eq!(evidence.schema_version, 3);
    assert_eq!(evidence.render_workers_started, 1);
    assert_eq!(evidence.render_workers_terminated, 1);
    assert_eq!(evidence.render_worker_panics, 0);
    assert_eq!(evidence.output.workers_started, 0);
    assert!(evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(!evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(evidence.all_workers_terminated());
}

#[test]
fn dirty_output_receipt_propagates_to_top_level_owner_facts() {
    let (output, _) = fake_output_with_control(FakeOutputControl {
        shutdown_evidence: Some(RealtimeAudioOutputShutdownEvidence {
            worker_owner_abandonments: 1,
            ..RealtimeAudioOutputShutdownEvidence::no_worker_owner()
        }),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence = playback.shutdown_and_wait();

    assert_eq!(evidence.output.worker_owner_abandonments, 1);
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn joined_render_worker_without_supervisor_stamp_fails_closed() {
    let (output, _) = fake_output();
    let playback = AudioPlayback::with_output_and_spawner(test_config(), output, |_, _, _| {
        thread::Builder::new().name("unstamped-render-worker".to_owned()).spawn(|| {})
    })
    .expect("spawn unstamped render worker");

    let evidence = playback.shutdown_and_wait();

    assert_eq!(evidence.render_workers_started, 1);
    assert_eq!(evidence.render_workers_terminated, 1);
    assert_eq!(evidence.render_worker_terminal_evidence_missing, 1);
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn begin_shutdown_only_sets_the_captured_output_signal() {
    let output_signal = Arc::new(AtomicBool::new(false));
    let foreign_shutdown_started = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        shutdown_signal: Some(Arc::clone(&output_signal)),
        shutdown_started: Some(Arc::clone(&foreign_shutdown_started)),
        ..FakeOutputControl::default()
    });
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    playback.begin_shutdown();

    assert!(output_signal.load(Ordering::Acquire));
    assert!(!foreign_shutdown_started.load(Ordering::Acquire));
    assert_eq!(
        playback.prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        ),
        Err(AudioPlaybackError::ExecutionUnavailable)
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).state,
        AudioPlaybackState::ExecutionUnavailable
    );
    let evidence = playback.shutdown_and_wait();
    assert!(foreign_shutdown_started.load(Ordering::Acquire));
    assert!(evidence.all_workers_terminated());
}

#[test]
fn shutdown_evidence_rejects_default_stale_and_incomplete_receipts() {
    assert!(!AudioPlaybackShutdownEvidence::default().all_workers_terminated());
    let clean = AudioPlaybackShutdownEvidence::no_owner();
    assert!(clean.all_workers_terminated());
    assert!(!AudioPlaybackShutdownEvidence { schema_version: 2, ..clean }.all_workers_terminated());
    assert!(!AudioPlaybackShutdownEvidence {
        shutdown_resource_facts_complete_at_deadline: false,
        ..clean
    }
    .all_workers_terminated());
    assert!(!AudioPlaybackShutdownEvidence {
        shutdown_coordinator_owner_abandonments: 1,
        ..clean
    }
    .all_workers_terminated());
}

#[test]
fn deadline_shutdown_returns_exact_clean_coordinator_receipt() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence = playback.shutdown_until(Instant::now() + Duration::from_secs(2));

    assert_eq!(evidence.schema_version, 3);
    assert_eq!(evidence.shutdown_coordinators_started, 1);
    assert_eq!(evidence.shutdown_coordinators_terminated, 1);
    assert_eq!(evidence.shutdown_coordinator_start_failures, 0);
    assert_eq!(evidence.shutdown_coordinator_panics, 0);
    assert_eq!(evidence.shutdown_coordinator_timeouts, 0);
    assert_eq!(evidence.shutdown_coordinator_detachments, 0);
    assert_eq!(evidence.shutdown_coordinator_owner_abandonments, 0);
    assert!(evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(!evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(evidence.all_workers_terminated());
}

#[test]
fn joined_completion_after_deadline_is_late_but_still_reclaimed() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let deadline = Instant::now() - Duration::from_secs(1);

    let evidence = playback.shutdown_until_with_spawner(deadline, |work| {
        let result = work();
        let carrier = thread::spawn(move || result);
        while !carrier.is_finished() {
            thread::yield_now();
        }
        Ok(carrier)
    });

    assert_eq!(evidence.shutdown_coordinators_started, 1);
    assert_eq!(evidence.shutdown_coordinators_terminated, 1);
    assert_eq!(evidence.shutdown_coordinator_timeouts, 1);
    assert_eq!(evidence.shutdown_coordinator_detachments, 0);
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn running_foreign_output_shutdown_times_out_and_detaches() {
    let shutdown_started = Arc::new(AtomicBool::new(false));
    let shutdown_release = Arc::new(AtomicBool::new(false));
    let drop_finished = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        shutdown_started: Some(Arc::clone(&shutdown_started)),
        shutdown_release: Some(Arc::clone(&shutdown_release)),
        drop_finished: Some(Arc::clone(&drop_finished)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence = playback.shutdown_until(Instant::now() + Duration::from_millis(20));

    let started_deadline = Instant::now() + Duration::from_secs(2);
    while !shutdown_started.load(Ordering::Acquire) && Instant::now() < started_deadline {
        thread::yield_now();
    }
    let observed_start = shutdown_started.load(Ordering::Acquire);
    shutdown_release.store(true, Ordering::Release);
    let drop_deadline = Instant::now() + Duration::from_secs(2);
    while !drop_finished.load(Ordering::Acquire) && Instant::now() < drop_deadline {
        thread::yield_now();
    }

    assert!(observed_start);
    assert_eq!(evidence.shutdown_coordinators_started, 1);
    assert_eq!(evidence.shutdown_coordinators_terminated, 0);
    assert_eq!(evidence.shutdown_coordinator_timeouts, 1);
    assert_eq!(evidence.shutdown_coordinator_detachments, 1);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
    assert!(drop_finished.load(Ordering::Acquire));
}

#[test]
fn coordinator_spawn_error_abandons_foreign_owner_without_caller_drop() {
    let output_drop_started = Arc::new(AtomicBool::new(false));
    let output_drop_release = Arc::new(AtomicBool::new(false));
    let error_dropped = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        drop_started: Some(Arc::clone(&output_drop_started)),
        drop_release: Some(Arc::clone(&output_drop_release)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let retirement_terminal = Arc::clone(&playback.render_retirement_workers[0].terminal);
    let observed_error_drop = Arc::clone(&error_dropped);

    let evidence = playback
        .shutdown_until_with_spawner(Instant::now() + Duration::from_secs(2), move |_work| {
            Err(io::Error::other(DropProbe { dropped: observed_error_drop }))
        });

    assert_eq!(evidence.shutdown_coordinators_started, 0);
    assert_eq!(evidence.shutdown_coordinator_start_failures, 1);
    assert_eq!(evidence.shutdown_coordinator_detachments, 0);
    assert!(evidence.shutdown_coordinator_owner_abandonments >= 2);
    assert!(!error_dropped.load(Ordering::Acquire));
    assert!(!output_drop_started.load(Ordering::Acquire));
    assert!(!evidence.all_workers_terminated());
    let terminal_deadline = Instant::now() + Duration::from_secs(2);
    while retirement_terminal.load(Ordering::Acquire) == RENDER_WORKER_TERMINAL_UNKNOWN
        && Instant::now() < terminal_deadline
    {
        thread::yield_now();
    }
    assert_eq!(
        retirement_terminal.load(Ordering::Acquire),
        RENDER_WORKER_TERMINAL_NORMAL
    );
    output_drop_release.store(true, Ordering::Release);
}

#[test]
fn coordinator_spawner_opaque_panic_never_drops_payload_or_foreign_owner() {
    let output_drop_started = Arc::new(AtomicBool::new(false));
    let output_drop_release = Arc::new(AtomicBool::new(false));
    let payload_dropped = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        drop_started: Some(Arc::clone(&output_drop_started)),
        drop_release: Some(Arc::clone(&output_drop_release)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let observed_payload_drop = Arc::clone(&payload_dropped);

    let evidence = playback
        .shutdown_until_with_spawner(Instant::now() + Duration::from_secs(2), move |_work| {
            std::panic::panic_any(DropProbe { dropped: observed_payload_drop })
        });

    assert_eq!(evidence.shutdown_coordinator_start_failures, 1);
    assert_eq!(evidence.shutdown_coordinator_spawner_panics, 1);
    assert!(evidence.shutdown_coordinator_owner_abandonments >= 2);
    assert!(!payload_dropped.load(Ordering::Acquire));
    assert!(!output_drop_started.load(Ordering::Acquire));
    assert!(!evidence.all_workers_terminated());
    output_drop_release.store(true, Ordering::Release);
}

#[test]
fn coordinator_join_opaque_panic_is_safe_and_retains_owner_abandonment() {
    let output_drop_started = Arc::new(AtomicBool::new(false));
    let output_drop_release = Arc::new(AtomicBool::new(false));
    let payload_dropped = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        drop_started: Some(Arc::clone(&output_drop_started)),
        drop_release: Some(Arc::clone(&output_drop_release)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let observed_payload_drop = Arc::clone(&payload_dropped);

    let evidence = playback.shutdown_until_with_spawner(
        Instant::now() + Duration::from_secs(2),
        move |work| {
            Ok(thread::spawn(move || {
                drop(work);
                std::panic::panic_any(DropProbe { dropped: observed_payload_drop })
            }))
        },
    );

    assert_eq!(evidence.shutdown_coordinators_started, 1);
    assert_eq!(evidence.shutdown_coordinators_terminated, 1);
    assert_eq!(evidence.shutdown_coordinator_panics, 1);
    assert!(evidence.shutdown_coordinator_owner_abandonments >= 2);
    assert!(!payload_dropped.load(Ordering::Acquire));
    assert!(!output_drop_started.load(Ordering::Acquire));
    assert!(!evidence.all_workers_terminated());
    output_drop_release.store(true, Ordering::Release);
}

#[test]
fn joined_coordinator_panic_after_deadline_is_also_timed_out() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence =
        playback.shutdown_until_with_spawner(Instant::now() - Duration::from_secs(1), |work| {
            let coordinator = thread::spawn(move || {
                drop(work);
                panic!("synthetic late coordinator panic")
            });
            while !coordinator.is_finished() {
                thread::yield_now();
            }
            Ok(coordinator)
        });

    assert_eq!(evidence.shutdown_coordinators_started, 1);
    assert_eq!(evidence.shutdown_coordinators_terminated, 1);
    assert_eq!(evidence.shutdown_coordinator_panics, 1);
    assert_eq!(evidence.shutdown_coordinator_timeouts, 1);
    assert_eq!(evidence.shutdown_coordinator_detachments, 0);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn opaque_foreign_shutdown_panic_is_caught_and_abandoned() {
    let payload_dropped = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        shutdown_panic_payload_dropped: Some(Arc::clone(&payload_dropped)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    let evidence = playback.shutdown_until(Instant::now() + Duration::from_secs(2));

    assert_eq!(evidence.foreign_owner_panics, 1);
    assert!(evidence.foreign_owner_abandonments >= 2);
    assert!(!payload_dropped.load(Ordering::Acquire));
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn opaque_render_worker_panic_payload_is_never_dropped_by_shutdown_caller() {
    let payload_dropped = Arc::new(AtomicBool::new(false));
    let observed_payload_drop = Arc::clone(&payload_dropped);
    let (output, _) = fake_output();
    let playback = AudioPlayback::with_output_and_spawner(test_config(), output, move |_, _, _| {
        thread::Builder::new()
            .name("mondrian-audio-render-opaque-panic-test".to_owned())
            .spawn(move || {
                std::panic::panic_any(DropProbe { dropped: observed_payload_drop });
            })
    })
    .expect("spawn injected render worker");

    let evidence = playback.shutdown_and_wait();

    assert_eq!(evidence.render_worker_panics, 1);
    assert_eq!(evidence.render_worker_owner_abandonments, 1);
    assert!(!payload_dropped.load(Ordering::Acquire));
    assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
    assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
    assert!(!evidence.all_workers_terminated());
}

#[test]
fn ordinary_drop_hands_blocking_foreign_output_to_detached_owner() {
    let drop_started = Arc::new(AtomicBool::new(false));
    let drop_release = Arc::new(AtomicBool::new(false));
    let drop_finished = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        drop_started: Some(Arc::clone(&drop_started)),
        drop_release: Some(Arc::clone(&drop_release)),
        drop_finished: Some(Arc::clone(&drop_finished)),
        ..FakeOutputControl::default()
    });
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let (drop_complete_tx, drop_complete_rx) = mpsc::channel();

    let dropper = thread::spawn(move || {
        drop(playback);
        drop_complete_tx.send(()).expect("publish ordinary drop completion");
    });
    let returned = drop_complete_rx.recv_timeout(Duration::from_secs(1)).is_ok();
    drop_release.store(true, Ordering::Release);
    dropper.join().expect("ordinary Audio Playback drop returns");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !drop_finished.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }

    assert!(
        returned,
        "ordinary Drop blocked on foreign output destruction"
    );
    assert!(drop_started.load(Ordering::Acquire));
    assert!(drop_finished.load(Ordering::Acquire));
}

#[test]
fn ordinary_owner_handoff_spawn_error_abandons_owner_and_foreign_error() {
    let owner_dropped = Arc::new(AtomicBool::new(false));
    let error_dropped = Arc::new(AtomicBool::new(false));
    let observed_error_drop = Arc::clone(&error_dropped);

    let evidence = handoff_ordinary_audio_owner_with_spawner(
        DropProbe { dropped: Arc::clone(&owner_dropped) },
        move |_work| Err(io::Error::other(DropProbe { dropped: observed_error_drop })),
    );

    assert_eq!(evidence.start_failures, 1);
    assert_eq!(evidence.spawner_panics, 0);
    assert_eq!(evidence.owner_abandonments, 2);
    assert!(!owner_dropped.load(Ordering::Acquire));
    assert!(!error_dropped.load(Ordering::Acquire));
}

#[test]
fn ordinary_owner_handoff_opaque_spawner_panic_is_safe() {
    let owner_dropped = Arc::new(AtomicBool::new(false));
    let payload_dropped = Arc::new(AtomicBool::new(false));
    let observed_payload_drop = Arc::clone(&payload_dropped);

    let evidence = handoff_ordinary_audio_owner_with_spawner(
        DropProbe { dropped: Arc::clone(&owner_dropped) },
        move |_work| std::panic::panic_any(DropProbe { dropped: observed_payload_drop }),
    );

    assert_eq!(evidence.start_failures, 1);
    assert_eq!(evidence.spawner_panics, 1);
    assert_eq!(evidence.owner_abandonments, 2);
    assert!(!owner_dropped.load(Ordering::Acquire));
    assert!(!payload_dropped.load(Ordering::Acquire));
}

#[test]
fn render_worker_spawn_error_hands_foreign_output_off_caller() {
    let drop_started = Arc::new(AtomicBool::new(false));
    let drop_release = Arc::new(AtomicBool::new(false));
    let drop_finished = Arc::new(AtomicBool::new(false));
    let (output, _) = fake_output_with_control(FakeOutputControl {
        drop_started: Some(Arc::clone(&drop_started)),
        drop_release: Some(Arc::clone(&drop_release)),
        drop_finished: Some(Arc::clone(&drop_finished)),
        ..FakeOutputControl::default()
    });

    let result = AudioPlayback::with_output_and_spawner(test_config(), output, |_, _, _| {
        Err(io::Error::other("synthetic render-worker spawn failure"))
    });

    drop_release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !drop_finished.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }

    assert!(matches!(
        result,
        Err(AudioPlaybackCreateError::RenderWorkerSpawn(_))
    ));
    assert!(drop_started.load(Ordering::Acquire));
    assert!(drop_finished.load(Ordering::Acquire));
}

#[test]
fn ordinary_drop_detaches_a_render_worker_that_has_not_finished() {
    let (output, _) = fake_output();
    let release = Arc::new(AtomicBool::new(false));
    let worker_release = Arc::clone(&release);
    let exited = Arc::new(AtomicBool::new(false));
    let worker_exited = Arc::clone(&exited);
    let playback = AudioPlayback::with_output_and_spawner(
        test_config(),
        output,
        move |render_queue, _, terminal| {
            thread::Builder::new().name("mondrian-audio-render-drop-test".to_owned()).spawn(
                move || {
                    supervise_render_worker(&terminal, || {
                        assert!(render_queue.pop().is_none());
                        while !worker_release.load(Ordering::Acquire) {
                            thread::yield_now();
                        }
                        worker_exited.store(true, Ordering::Release);
                    });
                },
            )
        },
    )
    .expect("spawn injected render worker");

    let (drop_complete_tx, drop_complete_rx) = mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(playback);
        drop_complete_tx.send(()).expect("publish drop completion");
    });
    let returned_without_worker_exit =
        drop_complete_rx.recv_timeout(Duration::from_secs(1)).is_ok();
    release.store(true, Ordering::Release);
    dropper.join().expect("ordinary Audio Playback drop must not panic");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !exited.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        returned_without_worker_exit,
        "ordinary drop blocked on the render worker"
    );
    assert!(exited.load(Ordering::Acquire));
}

#[test]
fn detached_production_render_worker_abandons_opaque_panic_inside_worker_runtime() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let terminal = Arc::clone(&playback.render_worker_terminal);
    let entered = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let payload_dropped = Arc::new(AtomicBool::new(false));
    playback
        .prepare(
            sample_position(0),
            Arc::new(DetachedPanicRenderer {
                entered: Arc::clone(&entered),
                released: Arc::clone(&released),
                payload_dropped: Arc::clone(&payload_dropped),
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("prepare detached-panic renderer");
    playback
        .poll(AudioPlaybackMode::Consume, sample_position(0))
        .expect("admit detached-panic work");

    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(entered.load(Ordering::Acquire));
    let (drop_complete_tx, drop_complete_rx) = mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(playback);
        drop_complete_tx.send(()).expect("publish playback drop completion");
    });
    let returned = drop_complete_rx.recv_timeout(Duration::from_secs(1)).is_ok();
    released.store(true, Ordering::Release);
    dropper.join().expect("ordinary Audio Playback drop returns");

    let deadline = Instant::now() + Duration::from_secs(2);
    while terminal.load(AtomicOrdering::Acquire) != RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
        && Instant::now() < deadline
    {
        thread::yield_now();
    }
    assert_eq!(
        terminal.load(AtomicOrdering::Acquire),
        RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
    );
    assert!(
        returned,
        "ordinary Audio Playback drop blocked on the render worker"
    );
    assert!(!payload_dropped.load(Ordering::Acquire));
}

#[test]
fn sample_anchor_validation_rejects_wrong_rate_and_negative_positions() {
    let (output, _) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let wrong_rate = AudioSamplePosition::new(
        0,
        AudioSampleRate::new(48_000).expect("alternate sample rate"),
    );

    assert!(matches!(
        playback.validate_anchor(wrong_rate),
        Err(AudioPlaybackError::InvalidSampleAnchor(
            AudioTimeError::RateMismatch { .. }
        ))
    ));
    assert_eq!(
        playback.validate_anchor(sample_position(-1)),
        Err(AudioPlaybackError::NegativeSampleAnchor)
    );
}

#[test]
fn invalid_prepare_anchor_changes_no_generation_renderer_or_output_state() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let before = playback.snapshot(AudioPlaybackMode::Idle);

    let error = playback
        .prepare(
            AudioSamplePosition::new(
                1,
                AudioSampleRate::new(48_000).expect("alternate sample rate"),
            ),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect_err("wrong sample rate must fail before commit");

    assert!(matches!(
        error,
        AudioPlaybackError::InvalidSampleAnchor(AudioTimeError::RateMismatch { .. })
    ));
    assert_eq!(playback.snapshot(AudioPlaybackMode::Idle), before);
    assert!(playback.renderer.is_none());
    assert_eq!(state.lock().queued_frames, 0);
}

#[test]
fn poll_sample_cursor_overflow_is_rejected_before_consuming_output_or_queue_state() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let position = sample_position(i64::MAX - 20);
    playback
        .prepare(
            position,
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("single anchor is representable");
    let before = playback.snapshot(AudioPlaybackMode::Consume);
    let (events_before, output_before, queued_before) = {
        let state = state.lock();
        (state.events.clone(), state.snapshot, state.queued_frames)
    };
    let pending_before = playback.render_queue.state.lock().pending.len();

    let result = playback.poll(AudioPlaybackMode::Consume, position);

    assert_eq!(result, Err(AudioPlaybackError::CoordinateOverflow));
    assert_eq!(playback.snapshot(AudioPlaybackMode::Consume), before);
    assert_eq!(
        playback.render_queue.state.lock().pending.len(),
        pending_before
    );
    let state = state.lock();
    assert_eq!(state.events, events_before);
    assert_eq!(state.snapshot, output_before);
    assert_eq!(state.queued_frames, queued_before);
}

#[test]
fn poll_generation_overflow_is_rejected_before_consuming_output_or_queue_state() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback.renderer = Some(PreparedAudioPcmRenderer {
        native_owner_binding_supported: false,
        native_observations_supported: false,
        materialization_id: mondrian_core::AudioPcmRendererMaterializationId::new(),
        owner: Arc::new(RecordingRenderer {
            requests: Arc::new(Mutex::new(Vec::new())),
            wrong_frame_count: false,
        }),
        continuity_model: AudioPcmContinuityModel::IndependentWindows,
        loop_range: None,
    });
    playback.generation = u64::MAX - 1;
    let position = sample_position(0);
    let before = playback.snapshot(AudioPlaybackMode::Consume);
    let (events_before, output_before, queued_before) = {
        let state = state.lock();
        (state.events.clone(), state.snapshot, state.queued_frames)
    };
    let pending_before = playback.render_queue.state.lock().pending.len();

    let result = playback.poll(AudioPlaybackMode::Consume, position);

    assert_eq!(result, Err(AudioPlaybackError::CoordinateOverflow));
    assert_eq!(playback.snapshot(AudioPlaybackMode::Consume), before);
    assert_eq!(
        playback.render_queue.state.lock().pending.len(),
        pending_before
    );
    let state = state.lock();
    assert_eq!(state.events, events_before);
    assert_eq!(state.snapshot, output_before);
    assert_eq!(state.queued_frames, queued_before);
}

#[test]
fn resampled_underrun_observes_interval_loss_before_full_frame_recovery() {
    let (output, state) = fake_output();
    let mut config = test_config();
    config.underrun_recovery_threshold_frames = 1;
    {
        let mut device = state.lock();
        let snapshot = device.snapshot.as_mut().unwrap();
        snapshot.stream_sample_rate = snapshot.contract.sample_rate * 2;
        snapshot.stream_underrun_frames = 1;
    }
    let mut playback = AudioPlayback::with_output(config, output).unwrap();
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .unwrap();
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).active_interval_underrun_frames,
        0
    );
    let mut poll = |total| {
        state.lock().snapshot.as_mut().unwrap().stream_underrun_frames = total;
        playback.poll(AudioPlaybackMode::Consume, sample_position(0)).unwrap()
    };
    let partial = poll(2);
    assert_eq!(partial.snapshot.active_interval_underrun_frames, 1);
    assert_eq!(partial.snapshot.underrun_recovery_count, 0);
    assert!(partial.events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::UnderrunObserved { delta_frames: 1, interval_total_frames: 1, .. }
    )));
    let complete = poll(3);
    assert_eq!(complete.snapshot.underrun_recovery_count, 1);
    assert!(!complete
        .events
        .iter()
        .any(|event| matches!(event, AudioPlaybackEvent::UnderrunObserved { .. })));
}

#[test]
fn isolated_underrun_preserves_master_but_sustained_missing_frames_reprime() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    poll_until_settled(&mut playback, sample_position(0));

    state.lock().snapshot.as_mut().expect("fake output").stream_underrun_frames = 4;
    let isolated = playback
        .poll(AudioPlaybackMode::Consume, sample_position(0))
        .expect("valid Audio Playback poll");
    assert_eq!(isolated.snapshot.state, AudioPlaybackState::Active);
    assert_eq!(isolated.snapshot.underrun_recovery_count, 0);
    assert!(
        isolated.events.contains(&AudioPlaybackEvent::UnderrunObserved {
            stream_generation: 4,
            delta_frames: 4,
            interval_total_frames: 4,
        })
    );

    state.lock().snapshot.as_mut().expect("fake output").stream_underrun_frames = 10;
    let recovering = playback
        .poll(AudioPlaybackMode::Consume, sample_position(40))
        .expect("valid Audio Playback poll");
    assert_eq!(recovering.snapshot.state, AudioPlaybackState::Recovering);
    assert_eq!(recovering.snapshot.underrun_recovery_count, 1);
    assert!(recovering.events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::UnderrunRecoveryStarted {
            stream_generation: 4,
            missing_frames: 10,
            threshold_frames: 10,
            final_output,
            final_media_anchor,
        } if final_output.active
            && final_output.stream_underrun_frames == 10
            && *final_media_anchor == sample_position(0)
    )));
    assert!(recovering.snapshot.output.is_some_and(|output| !output.active));

    poll_until_settled(&mut playback, sample_position(40));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).state,
        AudioPlaybackState::Active
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).active_interval_underrun_frames,
        0
    );
}

#[test]
fn new_generation_waits_for_callback_ack_then_clears_racing_old_pcm() {
    let (output, state) = fake_output();
    {
        let mut output = state.lock();
        output.events.clear();
        output.auto_confirm_quiescence = false;
        output.snapshot.as_mut().expect("fake output").active = true;
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    {
        let mut output = state.lock();
        assert_eq!(output.quiescence_revision, 1);
        // Models PCM made visible by an old callback/producer race after
        // the first defensive clear but before quiescence acknowledgement.
        output.queued_frames = 7;
        output.snapshot.as_mut().expect("fake output").buffered_frames = 7;
    }

    let waiting = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(0))
        .expect("quiescence wait is not an error");
    assert!(!playback.output_generation_ready);
    assert_eq!(waiting.snapshot.in_flight, 0);
    assert_eq!(state.lock().queued_frames, 7);
    assert!(requests.lock().is_empty());

    state.lock().confirmed_quiescence_revision = 1;
    poll_until_settled(&mut playback, sample_position(0));

    assert!(playback.output_generation_ready);
    assert_eq!(state.lock().queued_frames, 30);
    assert_eq!(
        requests.lock().iter().map(|request| request.start_sample).collect::<Vec<_>>(),
        vec![0, 10, 20]
    );
}

#[test]
fn newer_device_retirement_revision_waits_for_frozen_loss_event() {
    let (output, state) = fake_output();
    {
        let mut output = state.lock();
        output.events.clear();
        output.snapshot.as_mut().expect("fake output").active = true;
    }
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("prepare current generation");
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(
        playback.quiescence_token.map(|token| token.revision),
        Some(1)
    );
    assert_eq!(playback.stream_media_anchor, Some((4, sample_position(0))));

    let generation = playback.generation;
    let next_start_sample = playback.next_start_sample;
    let queued_frames = state.lock().queued_frames;

    let final_snapshot = {
        let mut output = state.lock();
        // Models the device worker's deactivation becoming visible before
        // CPAL stream destruction can publish its frozen Lost event.
        output.quiescence_revision = 2;
        output.confirmed_quiescence_revision = 2;
        output.snapshot.as_mut().expect("concrete output").active = false;
        output.snapshot.expect("concrete output")
    };
    let waiting = playback
        .poll(AudioPlaybackMode::Consume, sample_position(5_000))
        .expect("superseded quiescence waits for lifecycle evidence");
    assert_eq!(playback.generation, generation);
    assert_eq!(playback.next_start_sample, next_start_sample);
    assert_eq!(state.lock().queued_frames, queued_frames);
    assert_eq!(waiting.snapshot.in_flight, 0);

    {
        let mut output = state.lock();
        output.snapshot = None;
        output.events.push_back(RealtimeAudioOutputEvent::Lost {
            reason: RealtimeAudioOutputLossReason::ControlledRecycle,
            final_snapshot,
        });
    }
    let lost = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(0))
        .expect("consume frozen device-loss evidence");

    assert!(playback.quiescence_token.is_none());
    assert!(lost.events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::DeviceLost {
            reason: RealtimeAudioOutputLossReason::ControlledRecycle,
            ..
        }
    )));
}

#[test]
fn hidden_preroll_executes_stateful_history_and_trims_exact_elapsed_prefix() {
    let (output, state) = fake_output();
    state.lock().events.clear();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(StatefulRecordingRenderer { requests: Arc::clone(&requests) }),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("valid audio anchor");
    poll_until_settled_in_mode(
        &mut playback,
        sample_position(0),
        AudioPlaybackMode::Preroll,
    );

    playback.reprime(sample_position(0)).expect("restart exact hidden interval");
    requests.lock().clear();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let snapshot = playback
            .poll(AudioPlaybackMode::Consume, sample_position(5))
            .expect("exact hidden-preroll catch-up")
            .snapshot;
        if snapshot.in_flight == 0 && snapshot.output.is_some_and(|output| output.active) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }

    let snapshot = playback.snapshot(AudioPlaybackMode::Consume);
    assert_eq!(snapshot.media_anchor, Some(sample_position(5)));
    assert!(snapshot.output.is_some_and(|output| output.active));
    assert_eq!(state.lock().queued_frames, 25);
    let requests = requests.lock();
    assert_eq!(
        requests.iter().map(|request| request.start_sample).collect::<Vec<_>>(),
        vec![0, 10, 20]
    );
    let generation = AudioPcmRenderGeneration::new(snapshot.generation);
    assert_eq!(
        requests.iter().map(|request| request.continuity).collect::<Vec<_>>(),
        vec![
            AudioPcmContinuity::Enter(generation),
            AudioPcmContinuity::Continue(generation),
            AudioPcmContinuity::Continue(generation),
        ]
    );
}

#[test]
fn hidden_preroll_commits_to_a_current_callback_boundary() {
    let (output, state) = fake_output();
    state.lock().events.clear();
    let config = test_config();
    let period_frames = config.chunk_frames;
    let period = Duration::from_secs_f64(period_frames as f64 / f64::from(config.sample_rate));
    let origin = sample_position(0);
    let mut playback =
        AudioPlayback::with_output(config, output).expect("spawn test render worker");
    playback
        .prepare(
            origin,
            Arc::new(StatefulRecordingRenderer { requests: Arc::default() }),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("valid audio anchor");
    poll_until_settled_in_mode(&mut playback, origin, AudioPlaybackMode::Preroll);
    let generation = playback.generation;
    let queued_frames = {
        let mut output = state.lock();
        let current = output.snapshot.as_mut().expect("inactive output snapshot");
        current.last_callback_playback_delay = Some(period);
        current.last_callback_age = Some(period);
        let mut next = *current;
        next.callback_count += 1;
        next.callback_consumed_frames += period_frames as u64;
        next.last_callback_age = Some(Duration::ZERO);
        // An inactive callback completes after preflight samples the output
        // but before the output owner commits the prefix and activation.
        output.callback_on_buffer_query = Some(next);
        output.queued_frames
    };
    assert!(queued_frames >= config.preroll_frames + period_frames);

    let first = playback.poll(AudioPlaybackMode::Consume, origin).unwrap().snapshot;
    if first.output.is_some_and(|snapshot| !snapshot.active) {
        assert_eq!(
            state.lock().queued_frames,
            queued_frames,
            "stale activation trimmed PCM"
        );
        assert_eq!(first.media_anchor, None);
        playback.poll(AudioPlaybackMode::Consume, origin).unwrap();
    }

    let active = playback.snapshot(AudioPlaybackMode::Consume);
    assert!(active.output.is_some_and(|snapshot| snapshot.active));
    assert_eq!(active.generation, generation);
    assert_eq!(
        active.media_anchor,
        Some(sample_position(period_frames as i64))
    );
    assert_eq!(state.lock().queued_frames, queued_frames - period_frames);
}

#[test]
fn hidden_preroll_activation_includes_the_remaining_device_delay() {
    let (output, state) = fake_output();
    {
        let mut output = state.lock();
        let snapshot = output.snapshot.as_mut().expect("output snapshot");
        snapshot.callback_count = 1;
        snapshot.last_callback_playback_delay = Some(Duration::from_millis(20));
        snapshot.last_callback_age = Some(Duration::from_millis(5));
    }
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("production Audio Playback owner");
    playback.generation_render_anchor = Some(sample_position(0));
    let preflight = playback
        .validate_poll_arithmetic(AudioPlaybackMode::Consume, sample_position(5))
        .expect("bounded activation preflight");
    assert_eq!(
        preflight.elapsed_skip_frames,
        Some(20),
        "the first audible sample must include the remaining 15 ms device delay"
    );
    assert_eq!(preflight.activation_authority, Some(sample_position(20)));
    let frozen = playback
        .validate_poll_arithmetic(AudioPlaybackMode::Preroll, sample_position(5))
        .expect("frozen preroll");
    assert_eq!(frozen.elapsed_skip_frames, Some(5));
    assert_eq!(
        playback.validate_poll_arithmetic(AudioPlaybackMode::Consume, sample_position(i64::MAX)),
        Err(AudioPlaybackError::CoordinateOverflow)
    );
    state.lock().snapshot.as_mut().expect("output snapshot").last_callback_age = None;
    assert!(playback
        .validate_poll_arithmetic(AudioPlaybackMode::Consume, sample_position(5))
        .expect("unknown timing may fill but not activate")
        .activation_authority
        .is_none());
}

#[test]
fn hidden_preroll_catch_up_uses_physical_capacity_and_negative_delta_waits() {
    let (output, _) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback.generation_render_anchor = Some(sample_position(0));

    let exact_boundary = playback
        .validate_poll_arithmetic(AudioPlaybackMode::Preroll, sample_position(1_980))
        .expect("skip plus preroll exactly fits two-second queue");
    assert_eq!(exact_boundary.elapsed_skip_frames, Some(1_980));
    assert_eq!(exact_boundary.admission_target_frames, 2_000);
    assert_eq!(
        playback.validate_poll_arithmetic(AudioPlaybackMode::Preroll, sample_position(1_981)),
        Err(AudioPlaybackError::HiddenPrerollExceedsOutputCapacity {
            skip_frames: 1_981,
            preroll_frames: 20,
            capacity_frames: 2_000,
        })
    );

    playback.generation_render_anchor = Some(sample_position(10));
    let waiting = playback
        .validate_poll_arithmetic(AudioPlaybackMode::Preroll, sample_position(5))
        .expect("authority before hidden interval waits without unsigned wrap");
    assert_eq!(waiting.elapsed_skip_frames, None);
}

#[test]
fn output_rate_and_layout_mismatch_fail_before_playback_mutation() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let generation = playback.generation;

    state.lock().snapshot.as_mut().expect("fake output").contract.sample_rate = 48_000;
    assert_eq!(
        playback.prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        ),
        Err(AudioPlaybackError::OutputSampleRateMismatch { expected: 1_000, actual: 48_000 })
    );
    assert_eq!(playback.generation, generation);
    assert!(playback.renderer.is_none());

    state.lock().snapshot.as_mut().expect("fake output").contract.sample_rate = 1_000;
    state.lock().snapshot.as_mut().expect("fake output").contract.channel_layout =
        AudioChannelLayout::Mono;
    assert_eq!(
        playback.validate_anchor(sample_position(0)),
        Err(AudioPlaybackError::OutputChannelLayoutMismatch {
            expected: AudioChannelLayout::Stereo,
            actual: AudioChannelLayout::Mono,
        })
    );
    assert_eq!(playback.generation, generation);
    assert_eq!(state.lock().queued_frames, 0);
}

#[test]
fn opened_device_evidence_must_match_the_observed_stream_contract() {
    let (output, state) = fake_output();
    let observed = state.lock().snapshot.expect("fake output").contract;
    let mut selected = observed;
    selected.sample_rate = 48_000;
    state.lock().events = VecDeque::from([RealtimeAudioOutputEvent::Opened {
        stream_generation: 4,
        evidence: device_evidence(selected),
    }]);
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    let generation = playback.generation;

    assert_eq!(
        playback.poll(AudioPlaybackMode::Preroll, sample_position(0)),
        Err(AudioPlaybackError::OutputNegotiationEvidenceMismatch { selected, observed })
    );
    assert_eq!(playback.generation, generation);
    assert!(playback.latest_output_device_evidence().is_none());
}

#[test]
fn upstream_2997_subframe_sample_anchor_is_preserved_without_relowering() {
    let (output, state) = fake_output();
    {
        let mut output = state.lock();
        output.events.clear();
        output.snapshot.as_mut().expect("fake output").contract.sample_rate = 48_000;
    }
    let mut config = test_config();
    config.sample_rate = 48_000;
    let mut playback =
        AudioPlayback::with_output(config, output).expect("spawn test render worker");
    // 1,602 @ 48 kHz is the upstream exact/rounded sample result for a
    // 30000/1001-frame boundary; Media must preserve it verbatim.
    let anchor = AudioSamplePosition::new(
        1_602,
        AudioSampleRate::new(48_000).expect("test sample rate"),
    );
    playback
        .prepare(
            anchor,
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("exact sample anchor");

    assert_eq!(playback.generation_render_anchor, Some(anchor));
    assert_eq!(playback.next_start_sample, 1_602);
}

#[test]
fn device_open_does_not_reprime_suspended_source_while_awaiting_replacement() {
    let (output, state) = fake_output();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    let anchor = sample_position(40);
    playback
        .prepare(
            anchor,
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .unwrap();
    playback.suspend(anchor).unwrap();
    // The fake output already owns one pending Opened event.
    let opened = playback.poll(AudioPlaybackMode::AwaitingSource, anchor).unwrap();
    assert!(opened
        .events
        .iter()
        .any(|event| matches!(event, AudioPlaybackEvent::DeviceOpened { .. })));
    let generation = opened.snapshot.generation;
    for _ in 0..3 {
        let snapshot = playback.poll(AudioPlaybackMode::AwaitingSource, anchor).unwrap().snapshot;
        assert_eq!(snapshot.generation, generation);
        assert_eq!(snapshot.in_flight, 0);
        assert_eq!(snapshot.next_start_sample, anchor.sample());
        assert!(!snapshot.output.unwrap().active);
    }
    assert!(playback.generation_render_anchor.is_none());
    assert_eq!(state.lock().queued_frames, 0);
    assert!(requests.lock().is_empty());
}

#[test]
fn lifecycle_aggregate_retains_controlled_loss_anchor_across_async_reprime_and_reopen() {
    let (output, state) = fake_output();
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    poll_until_settled(&mut playback, sample_position(0));

    let mut final_output = state.lock().snapshot.expect("active fake output");
    final_output.active = false;
    state.lock().events.push_back(RealtimeAudioOutputEvent::Lost {
        reason: RealtimeAudioOutputLossReason::ControlledRecycle,
        final_snapshot: final_output,
    });
    playback
        .reprime(sample_position(40))
        .expect("new intent may race queued loss observation");
    state.lock().snapshot = None;

    let lost = playback
        .poll(AudioPlaybackMode::Consume, sample_position(40))
        .expect("consume frozen loss evidence");
    assert!(lost.events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::DeviceLost {
            reason: RealtimeAudioOutputLossReason::ControlledRecycle,
            final_media_anchor: Some(anchor),
            ..
        } if *anchor == sample_position(0)
    )));
    assert_eq!(lost.snapshot.output_lifecycle.opened_count, 1);
    assert_eq!(lost.snapshot.output_lifecycle.lost_count, 1);
    assert_eq!(lost.snapshot.output_lifecycle.controlled_recycle_count, 1);
    assert_eq!(lost.snapshot.output_lifecycle.backend_loss_count, 0);
    assert_eq!(lost.snapshot.output_lifecycle.last_lost_generation, Some(4));
    assert_eq!(
        lost.snapshot.output_lifecycle.last_loss,
        Some(AudioOutputLossSnapshot {
            reason: RealtimeAudioOutputLossReason::ControlledRecycle,
            final_output,
            final_media_anchor: Some(sample_position(0)),
        })
    );

    let mut reopened = final_output;
    reopened.stream_generation = 5;
    reopened.buffered_frames = 0;
    state.lock().snapshot = Some(reopened);
    state.lock().queued_frames = 0;
    state.lock().events.push_back(RealtimeAudioOutputEvent::Opened {
        stream_generation: 5,
        evidence: device_evidence(reopened.contract),
    });
    let reopened = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(40))
        .expect("install reopened output");
    assert_eq!(reopened.snapshot.output_lifecycle.opened_count, 2);
    assert_eq!(reopened.snapshot.output_lifecycle.lost_count, 1);
    assert_eq!(
        reopened.snapshot.output_lifecycle.last_opened_generation,
        Some(5)
    );
    assert_ne!(
        reopened.snapshot.output_lifecycle.last_opened_generation,
        reopened.snapshot.output_lifecycle.last_lost_generation
    );
}

#[cfg(feature = "validation")]
#[test]
fn public_controlled_recycle_seam_rejects_stale_generation_before_dispatch() {
    let (output, state) = fake_output();
    let playback =
        AudioPlayback::with_output(test_config(), output).expect("spawn test render worker");

    assert_eq!(
        playback.request_controlled_output_recycle(3),
        Err(AudioPlaybackValidationError::StreamGenerationMismatch { expected: 3, actual: 4 })
    );
    assert!(state.lock().controlled_recycle_requests.is_empty());
    playback
        .request_controlled_output_recycle(4)
        .expect("dispatch exact current stream generation");
    assert_eq!(state.lock().controlled_recycle_requests, vec![4]);
}

#[test]
fn reprime_discards_old_generation_completion_before_output() {
    let (output, state) = fake_output();
    let mut config = test_config();
    config.preroll_frames = 10;
    let mut playback =
        AudioPlayback::with_output(config, output).expect("spawn test render worker");
    let entered = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let canceled = Arc::new(AtomicBool::new(false));
    playback
        .prepare(
            sample_position(0),
            Arc::new(GateRenderer {
                entered: Arc::clone(&entered),
                released: Arc::clone(&released),
                canceled: Arc::clone(&canceled),
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    playback
        .poll(AudioPlaybackMode::Consume, sample_position(0))
        .expect("valid Audio Playback poll");
    let entered_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < entered_deadline {
        if entered.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(entered.load(Ordering::Acquire));

    let current_requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(40),
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&current_requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::IndependentWindows,
        )
        .expect("valid audio anchor");
    let cancellation_deadline = Instant::now() + Duration::from_millis(50);
    while Instant::now() < cancellation_deadline && !canceled.load(Ordering::Acquire) {
        thread::yield_now();
    }
    released.store(true, Ordering::Release);
    assert!(canceled.load(Ordering::Acquire));

    let settled_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settled_deadline {
        let snapshot = playback
            .poll(AudioPlaybackMode::Consume, sample_position(40))
            .expect("valid Audio Playback poll")
            .snapshot;
        if snapshot.stale_completion_count == 1
            && snapshot.in_flight == 0
            && snapshot.output.is_some_and(|output| output.buffered_frames == 30)
        {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }

    let snapshot = playback.snapshot(AudioPlaybackMode::Consume);
    assert_eq!(snapshot.stale_completion_count, 1);
    assert_eq!(snapshot.canceled_render_count, 2);
    assert_eq!(state.lock().queued_frames, 30);
    let current_requests = current_requests.lock();
    assert_eq!(
        current_requests.iter().map(|request| request.start_sample).collect::<Vec<_>>(),
        vec![40, 50, 60]
    );
    let generation = AudioPcmRenderGeneration::new(snapshot.generation);
    assert_eq!(
        current_requests.iter().map(|request| request.continuity).collect::<Vec<_>>(),
        vec![
            AudioPcmContinuity::Enter(generation),
            AudioPcmContinuity::Continue(generation),
            AudioPcmContinuity::Continue(generation),
        ]
    );
}

struct NativeHoldDeferredRenderer {
    entered: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
    notice: mondrian_core::NativeAudioReprepareNotice,
}

impl AudioPcmRenderer for NativeHoldDeferredRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        self.requests.lock().push(request);
        self.entered.store(true, Ordering::Release);
        while !self.release.load(Ordering::Acquire) && !cancellation.is_canceled() {
            thread::yield_now();
        }
        Ok(AudioPcmRenderOutcome::DeferredForReprepare(self.notice))
    }
}

struct NativeHoldRelease(Arc<AtomicBool>);
impl Drop for NativeHoldRelease {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct NativeHoldPlaybackFixture {
    playback: AudioPlayback,
    output_state: Arc<Mutex<FakeOutputState>>,
    requests: Arc<Mutex<Vec<AudioPcmRenderRequest>>>,
    retained_renderer: std::sync::Weak<dyn AudioPcmRenderer>,
}

fn native_hold_pending_playback() -> NativeHoldPlaybackFixture {
    let (output, state) = fake_output();
    state.lock().events.clear();
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let renderer: Arc<dyn AudioPcmRenderer> = Arc::new(NativeHoldDeferredRenderer {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        requests: Arc::clone(&requests),
        notice: mondrian_core::NativeAudioReprepareNotice {
            instance_id: mondrian_core::AudioProcessorInstanceId::new(),
            request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
        },
    });
    let retained = Arc::downgrade(&renderer);
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("serial render worker");
    // Declared after playback: panic unwinding releases the worker before
    // AudioPlayback waits for termination (reverse local drop order).
    let release_guard = NativeHoldRelease(Arc::clone(&release));
    playback
        .prepare(
            sample_position(0),
            renderer,
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("source");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
        playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("enter worker");
        thread::yield_now();
    }
    assert!(
        entered.load(Ordering::Acquire),
        "actual render worker did not enter"
    );
    // Existing output-adapter oracle represents a currently active stream.
    // The tested token protocol is actual Media code; this is no DAC proof.
    {
        let mut output = state.lock();
        output.auto_confirm_quiescence = false;
        let snapshot = output.snapshot.as_mut().expect("output");
        snapshot.active = true;
        snapshot.active_callback_consumed_frames = 10;
        snapshot.callback_consumed_frames = 10;
        snapshot.captured_at = Instant::now();
    }
    playback.media_anchor = Some(sample_position(0));
    release_guard.0.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    while (playback.native_control_hold.is_none() || playback.pcm_journal.old_work_unsettled())
        && Instant::now() < deadline
    {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("deferred completion");
        events.extend(poll.events);
        thread::yield_now();
    }
    assert!(
        playback.native_control_hold.is_some(),
        "typed deferred result not consumed"
    );
    assert!(
        !playback.pcm_journal.old_work_unsettled(),
        "old PCM completions must settle before output-token controls"
    );
    assert!(events.iter().any(
        |event| matches!(event, AudioPlaybackEvent::NativeReprepareRequired {
            final_output: Some(output), .. } if output.active_callback_consumed_frames == 10)
    ));
    assert!(!events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::NativeReprepareOutputQuiesced { .. }
    )));
    drop(release_guard);
    NativeHoldPlaybackFixture {
        playback,
        output_state: state,
        requests,
        retained_renderer: retained,
    }
}

fn retained_native_hold_output(playback: &AudioPlayback) -> NativeReprepareOutputRetired {
    match playback.native_control_hold {
        Some(NativeControlHold::Reprepare {
            phase: NativeRepreparePhase::OutputRetired(retired),
            ..
        }) => retired,
        _ => panic!("actual held output retirement is absent"),
    }
}

fn acknowledge_native_hold_output(
    playback: &mut AudioPlayback,
    state: &Arc<Mutex<FakeOutputState>>,
) {
    {
        let mut output = state.lock();
        output.confirmed_quiescence_revision = output.quiescence_revision;
    }
    playback
        .poll(AudioPlaybackMode::Preroll, sample_position(0))
        .expect("exact output ack");
    assert!(playback.native_control_output_retirement.unwrap().acknowledged);
}

#[test]
fn retained_reprepare_refuses_a_new_editor_before_queueing_control() {
    use mondrian_core::{
        NativeAudioEditorControlIntent as Intent, NativeAudioEditorControlRefusal as Refusal,
        NativeAudioEditorControlSubmission as Submission, NativeAudioEditorInsertion,
        NativeAudioEditorLocator, NativeAudioEditorOccurrenceOwner, NativeAudioEditorTitle,
    };
    let NativeHoldPlaybackFixture { mut playback, .. } = native_hold_pending_playback();
    let hold = playback.native_reprepare_pending_generation().expect("retained restart");
    let open = Intent::ResolveAndOpen {
        locator: NativeAudioEditorLocator {
            sequence: mondrian_core::SequenceId::new(),
            instance: mondrian_core::AudioProcessorInstanceId::new(),
            owner: NativeAudioEditorOccurrenceOwner::Track(mondrian_core::TrackId::new()),
            insertion: NativeAudioEditorInsertion::PreFader,
        },
        title: NativeAudioEditorTitle::new("new view".into()).unwrap(),
    };
    assert_eq!(
        playback.request_native_audio_editor(open).unwrap(),
        Submission::Refused(Refusal::ConfigurationPending)
    );
    assert_eq!(playback.native_reprepare_pending_generation(), Some(hold));
}

#[test]
fn native_reprepare_output_quiescence_waits_for_exact_token_then_captures_final_callback() {
    let NativeHoldPlaybackFixture {
        mut playback,
        output_state: state,
        requests,
        retained_renderer: retained,
    } = native_hold_pending_playback();
    let generation = playback.generation;
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .expect("early proof"));
    {
        let mut output = state.lock();
        let snapshot = output.snapshot.as_mut().expect("late callback");
        snapshot.active_callback_consumed_frames = 20;
        snapshot.callback_consumed_frames = 20;
        snapshot.captured_at = Instant::now();
    }
    for _ in 0..4 {
        let poll = playback
            .poll(AudioPlaybackMode::Preroll, sample_position(0))
            .expect("still waiting");
        assert_eq!(poll.snapshot.state, AudioPlaybackState::RepreparePending);
        assert!(!poll.events.iter().any(|event| matches!(
            event,
            AudioPlaybackEvent::NativeReprepareOutputQuiesced { .. }
        )));
    }
    {
        let mut output = state.lock();
        output.confirmed_quiescence_revision = output.quiescence_revision;
    }
    let poll = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(0))
        .expect("exact acknowledgement");
    let finals = poll
        .events
        .iter()
        .filter_map(|event| match event {
            AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                pending_generation,
                final_output,
                final_media_anchor,
            } => Some((*pending_generation, *final_output, *final_media_anchor)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(finals.len(), 1);
    assert_eq!(finals[0].0, generation);
    assert_eq!(
        finals[0].1.expect("post-quiescence snapshot").active_callback_consumed_frames,
        20
    );
    assert_eq!(finals[0].2, Some(sample_position(0)));
    let retirement = playback.native_control_output_retirement.unwrap();
    assert!(matches!(
        playback.native_control_hold,
        Some(NativeControlHold::Reprepare { phase: NativeRepreparePhase::WaitingOutput, .. })
    ));
    assert!(!playback
        .finalize_native_control_anchor(generation - 1, sample_position(20))
        .expect("stale generation"));
    assert!(playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .expect("same generation held anchor"));
    let retained_retirement = retained_native_hold_output(&playback);
    assert_eq!(
        retained_retirement,
        NativeReprepareOutputRetired {
            generation,
            renderer_id: playback.renderer.as_ref().unwrap().materialization_id,
            installed_generation: playback
                .owner_installation
                .current_claim()
                .unwrap()
                .map(|claim| claim.generation()),
            token: retirement.token,
            stream_generation: retirement.stream_generation,
            anchor: sample_position(20),
        }
    );
    assert!(playback.native_control_output_retirement.is_none());
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(90))
        .expect("same retirement cannot rewrite anchor twice"));
    assert_eq!(retained_native_hold_output(&playback), retained_retirement);
    assert_eq!(playback.next_start_sample, 20);
    assert_eq!(playback.generation_render_anchor, Some(sample_position(20)));
    for _ in 0..4 {
        let poll = playback
            .poll(AudioPlaybackMode::Preroll, sample_position(20))
            .expect("held source");
        assert_eq!(poll.snapshot.state, AudioPlaybackState::RepreparePending);
        assert_eq!(poll.snapshot.render_substitution_count, 0);
        assert_eq!(poll.snapshot.render_generation_recovery_count, 0);
        assert!(!poll.events.iter().any(|event| matches!(
            event,
            AudioPlaybackEvent::NativeReprepareOutputQuiesced { .. }
        )));
    }
    assert!(retained.upgrade().is_some());
    assert_eq!(state.lock().queued_frames, 0);
    assert!(requests
        .lock()
        .iter()
        .all(|request| request.continuity.generation().get() != generation));
    assert_eq!(playback.consecutive_render_generation_failures, 0);
}

#[test]
fn native_reprepare_output_quiescence_user_reprime_retires_old_anchor_and_pending_generation() {
    let NativeHoldPlaybackFixture {
        mut playback,
        output_state: state,
        requests,
        retained_renderer: _,
    } = native_hold_pending_playback();
    let old = playback.generation;
    acknowledge_native_hold_output(&mut playback, &state);
    assert!(playback.finalize_native_control_anchor(old, sample_position(20)).unwrap());
    assert_eq!(retained_native_hold_output(&playback).generation, old);
    playback
        .reprime(sample_position(170))
        .expect("explicit user seek while pending");
    let current = playback.generation;
    assert_eq!(current, old + 1);
    assert!(matches!(
        playback.native_control_hold,
        Some(NativeControlHold::Reprepare { phase: NativeRepreparePhase::WaitingOutput, .. })
    ));
    {
        let mut output = state.lock();
        output.confirmed_quiescence_revision = output.quiescence_revision;
    }
    let poll = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(170))
        .expect("new generation acknowledgement");
    assert!(poll.events.iter().any(
        |event| matches!(event, AudioPlaybackEvent::NativeReprepareOutputQuiesced {
            pending_generation, final_media_anchor: None, .. } if *pending_generation == current)
    ));
    assert!(!playback
        .finalize_native_control_anchor(old, sample_position(20))
        .expect("old final anchor cannot overwrite seek"));
    assert_eq!(playback.next_start_sample, 170);
    assert!(playback
        .finalize_native_control_anchor(current, sample_position(170))
        .expect("new held seek anchor"));
    let retired = retained_native_hold_output(&playback);
    assert_eq!(retired.generation, current);
    assert_eq!(retired.anchor, sample_position(170));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Preroll).state,
        AudioPlaybackState::RepreparePending
    );
    assert!(requests
        .lock()
        .iter()
        .all(|request| request.continuity.generation().get() != current));
}

#[test]
fn native_reprepare_output_quiescence_device_loss_keeps_pending_identity_and_frozen_authority() {
    let NativeHoldPlaybackFixture {
        mut playback,
        output_state: state,
        requests,
        retained_renderer: retained,
    } = native_hold_pending_playback();
    let old = playback.generation;
    acknowledge_native_hold_output(&mut playback, &state);
    assert!(playback.finalize_native_control_anchor(old, sample_position(20)).unwrap());
    let old_retired = retained_native_hold_output(&playback);
    assert!(old_retired.token.is_some());
    {
        let mut output = state.lock();
        let mut final_snapshot = output.snapshot.take().expect("destroyed stream's final evidence");
        final_snapshot.active_callback_consumed_frames = 20;
        final_snapshot.callback_consumed_frames = 20;
        output.events.push_back(RealtimeAudioOutputEvent::Lost {
            reason: RealtimeAudioOutputLossReason::ControlledRecycle,
            final_snapshot,
        });
    }
    let poll = playback
        .poll(AudioPlaybackMode::Preroll, sample_position(170))
        .expect("actual loss consumer");
    let current = poll.snapshot.generation;
    assert_eq!(current, old + 1);
    assert_eq!(poll.snapshot.state, AudioPlaybackState::DeviceUnavailable);
    assert_eq!(playback.native_control_hold_generation(), Some(current));
    assert!(matches!(
        playback.native_control_hold,
        Some(NativeControlHold::Reprepare { phase: NativeRepreparePhase::WaitingOutput, .. })
    ));
    assert!(poll.events.iter().any(
        |event| matches!(event, AudioPlaybackEvent::NativeReprepareOutputQuiesced {
            pending_generation, final_output: None, final_media_anchor: None,
        } if *pending_generation == current)
    ));
    assert!(playback
        .finalize_native_control_anchor(current, sample_position(170))
        .expect("unchanged accepted authority"));
    let retired = retained_native_hold_output(&playback);
    assert_eq!(retired.generation, current);
    assert_eq!(retired.renderer_id, old_retired.renderer_id);
    assert_eq!(retired.anchor, sample_position(170));
    assert_eq!(retired.token, None);
    assert_eq!(retired.stream_generation, None);
    assert_eq!(playback.next_start_sample, 170);
    assert_eq!(playback.consecutive_render_generation_failures, 0);
    assert!(retained.upgrade().is_some());
    assert!(requests
        .lock()
        .iter()
        .all(|request| request.continuity.generation().get() != current));
}

#[test]
fn native_reprepare_output_retirement_rechecks_token_readiness_and_old_work() {
    let NativeHoldPlaybackFixture { mut playback, output_state: state, .. } =
        native_hold_pending_playback();
    acknowledge_native_hold_output(&mut playback, &state);
    let generation = playback.generation;
    let token = playback.quiescence_token.unwrap();
    playback.quiescence_token =
        Some(RealtimeAudioOutputQuiescenceToken { revision: token.revision + 1, ..token });
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .unwrap());
    playback.quiescence_token = Some(token);
    playback.output_generation_ready = false;
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .unwrap());
    playback.output_generation_ready = true;
    let renderer_id = playback.renderer.as_ref().unwrap().materialization_id;
    // Model an outstanding old PCM completion, independently of output ack.
    playback.pcm_journal.hold(renderer_id, generation - 1, generation, 1).unwrap();
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .unwrap());
    assert!(matches!(
        playback.native_control_hold,
        Some(NativeControlHold::Reprepare { phase: NativeRepreparePhase::WaitingOutput, .. })
    ));
    assert!(playback.native_control_output_retirement.unwrap().acknowledged);
    playback.pcm_journal.settle_old_completion();
    assert!(playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .unwrap());
    assert_eq!(retained_native_hold_output(&playback).token, Some(token));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Preroll).state,
        AudioPlaybackState::RepreparePending
    );
}

#[test]
fn native_reprepare_output_retirement_records_current_source_generation() {
    let NativeHoldPlaybackFixture { mut playback, output_state: state, .. } =
        native_hold_pending_playback();
    // A real Core Source publication for this portable host fixture. It
    // supplies no native binding, SDK call or DSP permission.
    let (registration, _) = playback.owner_installation.register().unwrap();
    let reservation = playback.owner_installation.reserve_install(&registration, None).unwrap();
    let claim = playback.owner_installation.begin_commit(reservation).unwrap().commit().unwrap();
    acknowledge_native_hold_output(&mut playback, &state);
    let generation = playback.generation;
    assert!(playback
        .finalize_native_control_anchor(generation, sample_position(20))
        .unwrap());
    assert_eq!(
        retained_native_hold_output(&playback).installed_generation,
        Some(claim.generation())
    );
    playback.clear_source(sample_position(20)).unwrap();
    assert!(playback.native_control_hold.is_none());
    assert!(playback.owner_installation.current_claim().unwrap().is_none());
}

#[test]
fn native_reprepare_output_retirement_is_revoked_by_shutdown_or_execution_loss() {
    for shutdown in [true, false] {
        let NativeHoldPlaybackFixture { mut playback, output_state: state, .. } =
            native_hold_pending_playback();
        acknowledge_native_hold_output(&mut playback, &state);
        let generation = playback.generation;
        assert!(playback
            .finalize_native_control_anchor(generation, sample_position(20))
            .unwrap());
        assert_eq!(
            retained_native_hold_output(&playback).generation,
            generation
        );
        if shutdown {
            playback.begin_shutdown();
        } else {
            assert!(playback.mark_render_execution_unavailable());
        }
        assert!(matches!(
            playback.native_control_hold,
            Some(NativeControlHold::Reprepare { phase: NativeRepreparePhase::WaitingOutput, .. })
        ));
        assert!(playback.generation_cancellation.is_canceled());
        assert!(playback.native_control_cancellation.is_canceled());
        assert!(!playback
            .finalize_native_control_anchor(generation, sample_position(90))
            .unwrap());
    }
}

struct CompleteThenNativeDeferredRenderer {
    first: Mutex<Option<AudioBuffer>>,
    notice: mondrian_core::NativeAudioReprepareNotice,
}

impl AudioPcmRenderer for CompleteThenNativeDeferredRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn render(
        &self,
        _request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        match self.first.lock().take() {
            Some(buffer) => Ok(AudioPcmRenderOutcome::Rendered(buffer)),
            None => Ok(AudioPcmRenderOutcome::DeferredForReprepare(self.notice)),
        }
    }
}

fn complete_pcm_native_hold_fixture() -> (
    AudioPlayback,
    crate::pcm_allocation_probe::BackingOwnerProbe,
) {
    let config = test_config();
    let samples_len = config.chunk_frames * config.channel_layout.channel_count();
    let mut samples = Vec::with_capacity(samples_len + 17);
    samples.extend((0..samples_len).map(|sample| sample as f32 + 0.25));
    let backing = crate::pcm_allocation_probe::BackingOwnerProbe::track(samples.as_ptr());
    let renderer: Arc<dyn AudioPcmRenderer> = Arc::new(CompleteThenNativeDeferredRenderer {
        first: Mutex::new(Some(AudioBuffer {
            samples,
            sample_rate: config.sample_rate,
            channel_layout: config.channel_layout,
        })),
        notice: mondrian_core::NativeAudioReprepareNotice {
            instance_id: mondrian_core::AudioProcessorInstanceId::new(),
            request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
        },
    });
    let (output, state) = fake_output();
    state.lock().events.clear();
    let mut playback =
        AudioPlayback::with_output(config, output).expect("actual serial Media owner");
    playback
        .prepare(
            sample_position(0),
            renderer,
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual prepare");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("actual complete/deferred admission");
        if poll.snapshot.state == AudioPlaybackState::RepreparePending {
            return (playback, backing);
        }
        thread::yield_now();
    }
    panic!("actual complete PCM followed by native deferral never reached hold");
}

#[test]
fn native_retained_pcm_existing_owner_survives_output_clear_until_source_retirement() {
    let (mut playback, backing) = complete_pcm_native_hold_fixture();
    // Existing API oracle: actual f32 backing must still have one owner after
    // enqueue and native output clear. No new journal/hold method is called.
    assert_eq!(
        backing.dropped(),
        0,
        "complete generated PCM was discarded while its DSP owner is retained"
    );
    playback.clear_source(sample_position(0)).expect("explicit source retirement");
    assert_eq!(
        backing.dropped(),
        1,
        "explicit retirement releases the original retained PCM backing"
    );
}

#[test]
fn native_retained_pcm_existing_explicit_seek_retires_the_original_complete_owner() {
    let (mut playback, backing) = complete_pcm_native_hold_fixture();
    assert_eq!(
        backing.dropped(),
        0,
        "native hold lost its original complete PCM owner"
    );
    playback.reprime(sample_position(100)).expect("explicit fresh seek intent");
    assert_eq!(
        backing.dropped(),
        1,
        "fresh seek retires old continuous PCM rather than reusing it"
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).state,
        AudioPlaybackState::RepreparePending
    );
}

struct NativeInstallationProbe {
    verifier: Mutex<Option<AudioOwnerInstallationVerifier>>,
    calls: Mutex<Vec<(thread::ThreadId, AudioOwnerInstallationClaim)>>,
    entered: AtomicBool,
    release: AtomicBool,
    rejected: bool,
    gated: bool,
}

impl NativeInstallationProbe {
    fn new(rejected: bool, gated: bool) -> Arc<Self> {
        Arc::new(Self {
            verifier: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            entered: AtomicBool::new(false),
            release: AtomicBool::new(false),
            rejected,
            gated,
        })
    }
    fn verifier(&self) -> AudioOwnerInstallationVerifier {
        self.verifier.lock().clone().expect("actual registered Runtime")
    }
}

impl AudioPcmRenderer for NativeInstallationProbe {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        // This portable test adapter owns only the host fields declared here.
        let _ = registrar;
        Ok(())
    }
    fn owner_installation_verifier(&self) -> Option<AudioOwnerInstallationVerifier> {
        self.verifier.lock().clone()
    }
    fn bind_owner_installation(
        &self,
        verifier: AudioOwnerInstallationVerifier,
    ) -> Result<bool, AudioOwnerInstallationError> {
        assert!(
            matches!(
                verifier.current_claim(),
                Err(AudioOwnerInstallationError::NotInstalled
                    | AudioOwnerInstallationError::Superseded)
            ),
            "metadata registration must precede actual slot installation"
        );
        let mut current = self.verifier.lock();
        if let Some(current) = current.as_ref() {
            if !current.same_registration(&verifier) {
                return Err(AudioOwnerInstallationError::WrongRegistration);
            }
        } else {
            *current = Some(verifier);
        }
        Ok(true)
    }
    fn install_native_owner_bindings(
        &self,
        claim: &AudioOwnerInstallationClaim,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmNativeOwnerBindingStatus> {
        self.entered.store(true, Ordering::Release);
        if self.gated {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.release.load(Ordering::Acquire)
                && !cancellation.is_canceled()
                && Instant::now() < deadline
            {
                thread::yield_now();
            }
        }
        if cancellation.is_canceled() {
            return Ok(AudioPcmNativeOwnerBindingStatus::Unavailable(
                AudioPcmNativeOwnerBindingRefusal::Cancelled,
            ));
        }
        if self.verifier().validate(claim).is_err() {
            return Ok(AudioPcmNativeOwnerBindingStatus::Unavailable(
                AudioPcmNativeOwnerBindingRefusal::Superseded,
            ));
        }
        self.calls.lock().push((thread::current().id(), claim.clone()));
        Ok(if self.rejected {
            AudioPcmNativeOwnerBindingStatus::Unavailable(
                AudioPcmNativeOwnerBindingRefusal::ProcessorRejected,
            )
        } else {
            AudioPcmNativeOwnerBindingStatus::Ready
        })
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

pub(super) fn settle_native_installation(playback: &mut AudioPlayback) -> Vec<AudioPlaybackEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(
            playback
                .poll(AudioPlaybackMode::Idle, sample_position(0))
                .expect("paused actual owner poll")
                .events,
        );
        if playback.native_owner_binding_status().is_some() {
            return events;
        }
        thread::yield_now();
    }
    panic!("actual serial native binding work never completed");
}

#[test]
fn native_installation_actual_paused_slot_runs_binding_on_sole_serial_worker() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual Media slot exchange");
    let claim = renderer
        .verifier()
        .current_claim()
        .expect("actual installed slot, independent of queued readiness");
    let events = settle_native_installation(&mut playback);
    let calls = renderer.calls.lock();
    assert_eq!(calls.len(), 1);
    assert_ne!(
        calls[0].0,
        thread::current().id(),
        "native calls belong to the existing serial worker"
    );
    assert_eq!(calls[0].1.generation(), claim.generation());
    assert!(renderer.verifier().validate(&calls[0].1).is_ok());
    assert!(events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::NativeOwnerBindingsObserved {
            status: AudioPcmNativeOwnerBindingStatus::Ready,
            ..
        }
    )));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Idle).in_flight,
        0,
        "paused editor preparation must not manufacture PCM work"
    );
}

#[test]
fn native_installation_failed_actual_swap_preserves_previous_claim_and_renderer() {
    let (mut playback, output) = playback_with_buffered_frames(0);
    let before = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            before.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("old actual slot");
    settle_native_installation(&mut playback);
    let claim = before.verifier().current_claim().expect("old installed slot");
    let generation = playback.generation;
    let renderer_id = playback.renderer.as_ref().expect("old renderer").materialization_id;
    let after = NativeInstallationProbe::new(false, false);
    {
        let mut state = output.lock();
        state.snapshot.as_mut().expect("actual fake device").active = true;
        state.quiescence_revision = u64::MAX;
    }
    assert!(matches!(
        playback.prepare(
            sample_position(0),
            after.clone(),
            AudioPcmContinuityModel::GenerationState
        ),
        Err(AudioPlaybackError::OutputControl(
            RealtimeAudioOutputControlError::QuiescenceRevisionExhausted { .. }
        ))
    ));
    assert_eq!(playback.generation, generation);
    assert_eq!(
        playback.renderer.as_ref().expect("same old renderer").materialization_id,
        renderer_id
    );
    assert!(
        before.verifier().validate(&claim).is_ok(),
        "failed swap cannot revoke the still-current actual renderer"
    );
    assert!(
        after.verifier.lock().is_none(),
        "output preflight refuses before metadata registration"
    );
    output.lock().quiescence_revision = 0;
}

#[test]
fn native_installation_wrong_media_source_cannot_rebind_an_actual_runtime() {
    let (mut first, _) = playback_with_buffered_frames(0);
    let (mut second, _) = playback_with_buffered_frames(0);
    let renderer = NativeInstallationProbe::new(false, false);
    first
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual first owner");
    settle_native_installation(&mut first);
    let claim = renderer.verifier().current_claim().expect("bound to the first concrete source");
    assert!(matches!(
        second.prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState
        ),
        Err(AudioPlaybackError::OwnerInstallation(
            AudioOwnerInstallationError::WrongRegistration
        ))
    ));
    assert!(second.renderer.is_none());
    assert!(renderer.verifier().validate(&claim).is_ok());
}

#[test]
fn native_installation_refused_binding_keeps_valid_pcm_graph_without_editor_permission() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = NativeInstallationProbe::new(true, false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("valid actual DSP graph");
    settle_native_installation(&mut playback);
    assert_eq!(
        playback.native_owner_binding_status(),
        Some(AudioPcmNativeOwnerBindingStatus::Unavailable(
            AudioPcmNativeOwnerBindingRefusal::ProcessorRejected
        ))
    );
    assert!(playback.renderer.is_some());
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_generation_recovery_count,
        0
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        0
    );
}

#[test]
fn native_binding_in_flight_survives_pcm_suspend_without_rebinding() {
    struct ReleaseBinding(Arc<NativeInstallationProbe>);
    impl Drop for ReleaseBinding {
        fn drop(&mut self) {
            self.0.release.store(true, Ordering::Release);
        }
    }
    let (mut playback, output) = playback_with_buffered_frames(0);
    let renderer = NativeInstallationProbe::new(false, true);
    let release = ReleaseBinding(Arc::clone(&renderer));
    let deadline = Instant::now() + Duration::from_secs(2);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    let verifier = renderer.verifier();
    let claim = verifier.current_claim().unwrap();
    let materialization = playback.renderer.as_ref().unwrap().materialization_id;
    let old_generation = playback.generation;
    let old_pcm = playback.generation_cancellation.clone();
    let old_native = playback.native_control_cancellation.clone();
    while !renderer.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        renderer.entered.load(Ordering::Acquire),
        "real native binding callback is in flight"
    );
    {
        let mut state = output.lock();
        state.queued_frames = 11;
        let snapshot = state.snapshot.as_mut().unwrap();
        snapshot.active = true;
        snapshot.buffered_frames = 11;
    }
    let idle = playback.poll(AudioPlaybackMode::Idle, sample_position(5));
    if let Err(error) = idle {
        assert_eq!(
            error,
            AudioPlaybackError::FreshEntryOriginMismatch {
                required: sample_position(0),
                actual: sample_position(5),
            }
        );
    }
    assert!(old_pcm.is_canceled());
    assert_ne!(playback.generation, old_generation);
    assert!(!old_native.is_canceled());
    assert!(!playback.native_control_cancellation.is_canceled());
    assert!(verifier.validate(&claim).is_ok());
    assert_eq!(
        playback.owner_installation.current_claim().unwrap().unwrap().generation(),
        claim.generation()
    );
    assert_eq!(
        playback.renderer.as_ref().unwrap().materialization_id,
        materialization
    );
    assert_eq!(playback.generation_render_anchor, None);
    assert!(playback.render_blocked);
    assert!(!output.lock().snapshot.unwrap().active);
    assert_eq!(output.lock().queued_frames, 0);
    release.0.release.store(true, Ordering::Release);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(playback.poll(AudioPlaybackMode::Idle, sample_position(5)).unwrap().events);
        if playback.native_owner_binding_status() == Some(AudioPcmNativeOwnerBindingStatus::Ready) {
            break;
        }
        thread::yield_now();
    }
    assert_eq!(
        playback.native_owner_binding_status(),
        Some(AudioPcmNativeOwnerBindingStatus::Ready)
    );
    assert!(events.iter().any(|event| matches!(event,
        AudioPlaybackEvent::NativeOwnerBindingsObserved {
            generation, status: AudioPcmNativeOwnerBindingStatus::Ready, ..
        } if *generation == old_generation
    )));
    let calls = renderer.calls.lock();
    assert_eq!(
        calls.len(),
        1,
        "same callback completes; no replacement binding is queued"
    );
    assert_eq!(calls[0].1.generation(), claim.generation());
    drop(calls);
    assert!(verifier.validate(&claim).is_ok());
    assert_eq!(
        playback.renderer.as_ref().unwrap().materialization_id,
        materialization
    );
    assert_eq!(playback.in_flight, 0);
    assert!(playback.render_blocked);
    assert_eq!(playback.generation_render_anchor, None);
    assert_eq!(output.lock().queued_frames, 0);
    assert!(!output.lock().snapshot.unwrap().active);
    // Identity witness only after the real callback has completed: cancelling
    // the captured clone must affect the retained token, not a new token.
    old_native.cancel();
    assert!(playback.native_control_cancellation.is_canceled());
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn native_installation_late_old_worker_completion_cannot_publish_into_replacement_slot() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let before = NativeInstallationProbe::new(false, true);
    playback
        .prepare(
            sample_position(0),
            before.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("first actual slot");
    let old_claim = before.verifier().current_claim().expect("first claim");
    let deadline = Instant::now() + Duration::from_secs(2);
    while !before.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        before.entered.load(Ordering::Acquire),
        "actual binding callback entered"
    );
    let after = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            after.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual replacement while old work is queued/running");
    before.release.store(true, Ordering::Release);
    let events = settle_native_installation(&mut playback);
    assert!(
        before.calls.lock().is_empty(),
        "canceled old work may not acquire a current binding"
    );
    assert_eq!(
        before.verifier().validate(&old_claim),
        Err(AudioOwnerInstallationError::Superseded)
    );
    assert_eq!(after.calls.lock().len(), 1);
    assert!(events.iter().all(|event| !matches!(event, AudioPlaybackEvent::NativeOwnerBindingsObserved { generation, .. } if *generation < playback.generation)));
    assert!(
        playback.stale_completion_count > 0,
        "old completion is retired through the existing generation gate"
    );
}

#[test]
fn native_installation_same_arc_reprime_reads_fresh_runtime_registration_and_clear_revokes() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual initial slot");
    settle_native_installation(&mut playback);
    let old_verifier = renderer.verifier();
    let old_claim = old_verifier.current_claim().expect("old current Runtime");
    // This probe models a proven same-Arc Runtime replacement. Only the
    // actual Media source supplies the next registration, never a foreign
    // source or caller-authored owner ID. The public renderer getter must
    // be re-read rather than its old wrapper registration reused.
    let (_, fresh) = playback.owner_installation.register().expect("same actual slot source");
    *renderer.verifier.lock() = Some(fresh.clone());
    playback
        .reprime(sample_position(0))
        .expect("actual same-Arc slot generation swap");
    settle_native_installation(&mut playback);
    assert_eq!(
        old_verifier.validate(&old_claim),
        Err(AudioOwnerInstallationError::Superseded)
    );
    let current = fresh.current_claim().expect("only the actual replacement Runtime is current");
    assert_eq!(
        renderer.calls.lock().last().expect("fresh callback").1.generation(),
        current.generation()
    );
    playback.clear_source(sample_position(0)).expect("actual clear exchange");
    assert_eq!(
        fresh.validate(&current),
        Err(AudioOwnerInstallationError::NotInstalled)
    );
}

#[cfg(test)]
mod native_editor_media_contracts;

mod native_author_media_contracts;
mod native_child_settlement_contracts;
#[cfg(test)]
mod native_diagnostic_contracts;
