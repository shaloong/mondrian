use super::*;

#[test]
fn fractional_video_frame_end_stays_on_the_last_owned_sample_until_wrap() {
    use mondrian_core::TimelineTimeRange;

    let grid = Rational::new(1001, 30_000);
    let frame = |number| FramePosition::new(number, grid);
    let time = |number| TimelineTime::from_frame_position(frame(number)).unwrap();
    let rate = AudioSampleRate::new(48_000).unwrap();
    let range =
        AudioSampleLoop::from_timeline(TimelineTimeRange::new(time(1), time(3)).unwrap(), rate)
            .unwrap();
    let binding = PlaybackTimelineBinding::new(None, 1, grid, 12).unwrap();
    let mut engine = PlaybackEngine::new(grid, PlaybackPolicy::default()).unwrap();
    let at =
        |ns| MonotonicTimestamp::from_duration(Duration::from_nanos(u64::try_from(ns).unwrap()));
    engine.play_timeline_with_loop(binding, frame(0), range, at(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, at(0)).unwrap();
    let traversal = engine.frame_loop().unwrap();
    assert_eq!(traversal.frame_at_offset(0, 4), Some(1));
    assert_eq!(traversal.frame_at_offset(3, 2), Some(2));
    assert_eq!(traversal.offset_to_frame(3, 1), Some(1));
    assert_eq!(traversal.offset_to_frame(3, 4), None);

    let exclusive_sample = audio_sample_position_ns_floor(range.end()).unwrap();
    let terminal_picture = timeline_frame_boundary_ns(frame(4)).unwrap();
    assert!(terminal_picture < exclusive_sample);
    let before = engine.monotonic_high_water();
    let demand = engine.frame_demand();
    assert_eq!(
        engine.projected_synthetic_frame_at(at(terminal_picture)),
        Ok(Some(3))
    );
    assert_eq!(
        engine.projected_synthetic_frame_at(at(exclusive_sample)),
        Ok(Some(1))
    );
    assert_eq!(engine.monotonic_high_water(), before);
    assert_eq!(engine.frame_demand(), demand);
    assert_eq!(
        engine.tick(at(terminal_picture)).unwrap().position,
        frame(3)
    );
    assert_eq!(
        engine.tick(at(exclusive_sample)).unwrap().position,
        frame(1)
    );
}

#[test]
fn subframe_loop_head_exposes_only_its_remaining_samples() {
    use mondrian_core::TimelineTimeRange;

    let grid = Rational::new(1001, 30_000);
    let frame = |number| FramePosition::new(number, grid);
    let rate = AudioSampleRate::new(48_000).unwrap();
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(
            TimelineTime::new(1, 2).unwrap(),
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap(),
        rate,
    )
    .unwrap();
    let binding = PlaybackTimelineBinding::new(None, 1, grid, 120).unwrap();
    let phase_budget = Duration::from_millis(20);
    let policy = PlaybackPolicy {
        max_video_presentation_phase_error: phase_budget,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(grid, policy).unwrap();
    let at =
        |ns| MonotonicTimestamp::from_duration(Duration::from_nanos(u64::try_from(ns).unwrap()));
    engine.play_timeline_with_loop(binding, frame(0), range, at(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, at(0)).unwrap();

    let wrap = audio_sample_position_ns_floor(range.end()).unwrap();
    let head = audio_sample_position_ns_floor(range.start()).unwrap();
    let next_frame = timeline_frame_boundary_ns(frame(15)).unwrap();
    let head_duration = next_frame - head;
    assert_eq!(head_duration, 500_000);
    let frame_start = timeline_frame_boundary_ns(frame(14)).unwrap();
    let frame_phase = timeline_position_ns_floor(frame(14)).unwrap();
    assert_eq!(engine.tick(at(frame_start)).unwrap().position, frame(14));
    let initial = engine.frame_demand().unwrap();
    assert_eq!(
        initial.deadline,
        Some(at(frame_phase + phase_budget.as_nanos() as i128))
    );
    assert_eq!(engine.tick(at(head)).unwrap().position, frame(14));
    assert_eq!(
        engine.frame_demand().unwrap().identity(),
        initial.identity()
    );

    assert_eq!(engine.tick(at(wrap)).unwrap().position, frame(14));
    assert_ne!(
        engine.frame_demand().unwrap().identity(),
        initial.identity()
    );
    assert_eq!(
        engine.frame_demand().unwrap().deadline,
        Some(at(wrap + head_duration))
    );
    assert_eq!(
        engine.tick(at(wrap + head_duration - 1)).unwrap().position,
        frame(14)
    );
    assert_eq!(
        engine.tick(at(wrap + head_duration)).unwrap().position,
        frame(15)
    );

    let mut audio = PlaybackEngine::new(grid, policy).unwrap();
    audio.play_timeline_with_loop(binding, frame(0), range, at(0)).unwrap();
    audio.complete_priming(ClockMaster::Synthetic, at(0)).unwrap();
    let observe = |engine: &mut PlaybackEngine, frames, timestamp| {
        let mut observation = audio_observation(engine, frames, timestamp);
        observation.estimated_latency_frames = 0;
        engine.observe_audio_device_clock(observation).unwrap()
    };
    assert_eq!(
        observe(&mut audio, 0, at(0)).clock_master,
        Some(ClockMaster::AudioDevice)
    );
    let samples_at_wrap = u64::try_from(range.end().sample()).unwrap();
    assert_eq!(
        observe(&mut audio, samples_at_wrap, at(wrap)).position,
        frame(14)
    );
    let demand = audio.pending_frame_demand().unwrap();
    let ticket = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready);
    let inside = at(wrap + head_duration / 2);
    assert_eq!(
        audio.frame_presentation_delivery_kind(ticket, inside).unwrap(),
        Some(FrameDeliveryKind::Ready)
    );
    assert_eq!(
        audio
            .frame_presentation_delivery_kind(ticket, at(wrap + head_duration))
            .unwrap(),
        Some(FrameDeliveryKind::Late),
        "the clipped frame ends even if generic late grace remains"
    );
    let evidence = audio
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(demand.identity(), FrameDeliveryKind::Ready)
                .complete_at(inside),
        )
        .unwrap();
    assert_eq!(evidence.presentation_reference_ns(), Some(head));
    assert_eq!(
        evidence.clock_phase().unwrap().phase_ns() - head,
        head_duration / 2
    );
}

#[test]
fn loop_wraps_video_without_rewinding_the_device_or_renewing_old_tickets() {
    use mondrian_core::TimelineTimeRange;

    let grid = Rational::new(1, 20);
    let rate = AudioSampleRate::new(48_000).unwrap();
    let frame = |number| FramePosition::new(number, grid);
    let time = |number| TimelineTime::from_frame_position(frame(number)).unwrap();
    let range =
        AudioSampleLoop::from_timeline(TimelineTimeRange::new(time(1), time(2)).unwrap(), rate)
            .unwrap();
    let binding = PlaybackTimelineBinding::new(None, 1, grid, 3).unwrap();
    let mut engine = PlaybackEngine::new(grid, PlaybackPolicy::default()).unwrap();
    let epoch = engine.play_timeline_with_loop(binding, frame(0), range, ts(0)).unwrap().epoch;
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let observe = |engine: &mut PlaybackEngine, ms| {
        let mut observation = audio_observation(engine, ms * 48, ts(ms));
        observation.estimated_latency_frames = 0;
        engine.observe_audio_device_clock(observation).unwrap()
    };
    assert_eq!(
        observe(&mut engine, 0).clock_master,
        Some(ClockMaster::AudioDevice)
    );
    assert_eq!(engine.projected_synthetic_frame_at(ts(0)).unwrap(), None);
    assert_eq!(observe(&mut engine, 100).position, frame(2));
    let before_wrap = engine.pending_frame_demand().unwrap();
    assert!(before_wrap.deadline.unwrap() <= ts(150));
    assert_eq!(
        engine.next_wake(ts(150)).unwrap().unwrap().after(),
        Duration::ZERO
    );
    let ticket = FramePresentationTicket::for_demand(before_wrap, FramePresentationQuality::Ready);
    assert_eq!(
        engine.frame_presentation_delivery_kind(ticket, ts(150)).unwrap(),
        Some(FrameDeliveryKind::Late)
    );

    let wrapped = observe(&mut engine, 150);
    assert_eq!(wrapped.position, frame(1));
    assert_eq!(wrapped.state, TransportState::Playing);
    assert_eq!(wrapped.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(wrapped.epoch, epoch);
    assert_eq!(
        engine.authoritative_audio_sample_position_at(epoch, ts(150), rate).unwrap(),
        range.end()
    );
    assert_ne!(
        engine.pending_frame_demand().unwrap().identity(),
        before_wrap.identity()
    );
    assert_eq!(
        engine.frame_presentation_delivery_kind(ticket, ts(150)).unwrap(),
        None
    );

    let first_cycle = engine.pending_frame_demand().unwrap();
    assert_eq!(observe(&mut engine, 250).position, frame(1));
    assert_ne!(
        engine.pending_frame_demand().unwrap().identity(),
        first_cycle.identity()
    );
    assert_eq!(
        engine.audio_device_lost(ts(300)).unwrap().position,
        frame(2)
    );
    let fallback = engine.tick(ts(350)).unwrap();
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(fallback.position, frame(1));
    assert_eq!(
        engine
            .authoritative_audio_sample_position_at(epoch, ts(350), rate)
            .unwrap()
            .sample(),
        16_800
    );

    let hold = engine.hold_for_native_audio_control(31, None, ts(400)).unwrap();
    assert_eq!(engine.snapshot().position, frame(2));
    assert!(engine.finalize_native_audio_control_hold(hold, None, ts(410)).unwrap());
    assert!(engine.finish_native_audio_control_hold_reprime(hold, binding, ts(420)).unwrap());
    let replacement = engine.snapshot();
    assert_ne!(replacement.epoch, epoch);
    assert_eq!(replacement.position, frame(2));
    assert_eq!(engine.sample_loop(), Some(range));
    assert_eq!(
        engine
            .authoritative_audio_sample_position_at(replacement.epoch, ts(420), rate)
            .unwrap()
            .sample(),
        19_200
    );
    engine.complete_priming(ClockMaster::Synthetic, ts(420)).unwrap();
    assert_eq!(engine.tick(ts(470)).unwrap().position, frame(1));

    let before_seek = engine.snapshot();
    assert_eq!(
        engine.seek_timeline(binding, frame(3), ts(480)),
        Err(PlaybackError::InvalidPlaybackLoop)
    );
    assert_eq!(engine.snapshot(), before_seek);
    let seek = engine.seek_timeline(binding, frame(2), ts(480)).unwrap();
    assert_ne!(seek.epoch, replacement.epoch);
    assert_eq!(engine.sample_loop(), Some(range));
    engine.complete_priming(ClockMaster::Synthetic, ts(480)).unwrap();
    assert_eq!(engine.tick(ts(530)).unwrap().position, frame(1));
}

#[test]
fn fractional_sample_wrap_uses_the_device_timestamp_at_each_cycle() {
    use mondrian_core::TimelineTimeRange;

    let rate = AudioSampleRate::new(44_100).unwrap();
    let position = |sample| AudioSamplePosition::new(sample, rate);
    let ns = |sample| audio_sample_position_ns_floor(position(sample)).unwrap();
    let start = TimelineTime::new(11, i64::from(rate.hz())).unwrap();
    let duration = TimelineTime::new(7, i64::from(rate.hz())).unwrap();
    let range =
        AudioSampleLoop::from_timeline(TimelineTimeRange::new(start, duration).unwrap(), rate)
            .unwrap();
    for iteration in 1..=6 {
        let boundary = 18 + (iteration - 1) * 7;
        let before = project_loop_phase(range, ns(boundary) - 1).unwrap();
        let after = project_loop_phase(range, ns(boundary)).unwrap();
        assert_eq!(before.iteration, i128::from(iteration - 1));
        assert_eq!(before.until_wrap_ns, 1);
        assert_eq!(after.iteration, i128::from(iteration));
        assert!(after.position_ns.abs_diff(ns(range.project_sample(boundary))) <= 1);
        assert_eq!(after.until_wrap_ns, ns(boundary + 7) - ns(boundary));
    }
}

#[test]
fn frame_period_uses_the_bound_grid_and_active_signed_rate() {
    for (grid, rate, period_ns) in [
        (Rational::new(1, 24), PlaybackRate::FORWARD_1X, 41_666_667),
        (
            Rational::new(1001, 30000),
            PlaybackRate::FORWARD_1X,
            33_366_667,
        ),
        (Rational::new(1, 60), PlaybackRate::FORWARD_1X, 16_666_667),
        (Rational::new(1, 60), PlaybackRate::REVERSE_1X, 16_666_667),
        (
            Rational::new(1, 60),
            PlaybackRate::new(2, 1).unwrap(),
            8_333_334,
        ),
        (
            Rational::new(1, 60),
            PlaybackRate::new(-2, 1).unwrap(),
            8_333_334,
        ),
        (
            Rational::new(1, 60),
            PlaybackRate::new(1, 2).unwrap(),
            33_333_334,
        ),
        (
            Rational::new(1001, 24000),
            PlaybackRate::new(1, 2).unwrap(),
            83_416_667,
        ),
    ] {
        let mut engine = PlaybackEngine::new(grid, PlaybackPolicy::default()).unwrap();
        engine.rate = rate;
        let before = engine.snapshot();
        assert_eq!(engine.frame_period(), Ok(Duration::from_nanos(period_ns)));
        assert_eq!(
            engine.snapshot(),
            before,
            "a diagnostic budget cannot advance transport"
        );
    }
}

#[test]
fn frame_period_fails_closed_when_duration_cannot_be_represented() {
    let mut engine =
        PlaybackEngine::new(Rational::new(i64::MAX, 1), PlaybackPolicy::default()).unwrap();
    engine.rate = PlaybackRate::new(1, u16::MAX).unwrap();
    let before = engine.snapshot();
    assert_eq!(
        engine.frame_period(),
        Err(PlaybackError::TransportArithmeticOverflow)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn authoritative_monotonic_timestamp_addition_fails_closed_on_overflow() {
    assert_eq!(
        MonotonicTimestamp::ZERO.checked_add(Duration::from_millis(5)),
        Ok(ts(5))
    );
    assert_eq!(
        MonotonicTimestamp::from_duration(Duration::MAX).checked_add(Duration::from_nanos(1)),
        Err(PlaybackError::TransportArithmeticOverflow)
    );
}

#[test]
fn preview_resolution_scale_exposes_exact_adapter_divisors() {
    assert_eq!(PreviewResolutionScale::Full.dimension_divisor(), 1);
    assert_eq!(PreviewResolutionScale::Half.dimension_divisor(), 2);
    assert_eq!(PreviewResolutionScale::Quarter.dimension_divisor(), 4);
}

#[test]
fn frame_delivery_round_trips_opaque_demand_identity() {
    let identity = FrameDemandIdentity {
        epoch: PlaybackEpoch::fixture(7),
        quality_revision: 3,
        sequence: FrameDemandSequence(11),
        target_frame: 42,
    };
    let delivery =
        FrameDeliveryCandidate::for_demand(identity, FrameDeliveryKind::Ready).complete_at(ts(1));

    assert_eq!(delivery.identity(), identity);
    assert_eq!(delivery.completed_at(), ts(1));
}

#[test]
fn presentation_ticket_classifies_completion_at_the_final_deadline() {
    let demand = FrameDemand {
        kind: FrameDemandKind::TimedPlayback,
        epoch: PlaybackEpoch::fixture(7),
        quality_revision: 3,
        sequence: FrameDemandSequence(11),
        sequence_id: None,
        timeline_revision: 9,
        target: FramePosition::new(42, Rational::new(1, 25)),
        deadline: Some(ts(40)),
        late_presentation_grace_ns: 5_000_000,
        preview_scale: PreviewResolutionScale::Full,
    };
    let ready = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready);
    let degraded = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Degraded);

    assert_eq!(ready.delivery_kind_at(ts(39)), FrameDeliveryKind::Ready);
    assert_eq!(
        degraded.delivery_kind_at(ts(39)),
        FrameDeliveryKind::Degraded
    );
    assert_eq!(ready.complete_at(ts(39)).kind(), FrameDeliveryKind::Ready);
    assert_eq!(
        degraded.complete_at(ts(39)).kind(),
        FrameDeliveryKind::Degraded
    );
    assert_eq!(
        ready.delivery_kind_at(ts(40)),
        FrameDeliveryKind::Degraded,
        "delivery inside the late-presentation grace is presented degraded"
    );
    assert_eq!(
        ready.complete_at(ts(40)).kind(),
        FrameDeliveryKind::Degraded,
        "completion at the deadline is still presented degraded within grace"
    );
    assert_eq!(
        ready.delivery_kind_at(ts(44)),
        FrameDeliveryKind::Degraded,
        "delivery at the grace boundary remains presentable"
    );
    assert_eq!(
        ready.delivery_kind_at(ts(45)),
        FrameDeliveryKind::Degraded,
        "completion exactly at the grace boundary is still presentable"
    );
    assert_eq!(ready.delivery_kind_at(ts(46)), FrameDeliveryKind::Late);
    assert_eq!(ready.complete_at(ts(46)).kind(), FrameDeliveryKind::Late);
    assert_eq!(
        degraded.complete_at(ts(41)).kind(),
        FrameDeliveryKind::Degraded
    );
    assert_eq!(
        degraded.complete_at(ts(45)).kind(),
        FrameDeliveryKind::Degraded
    );
    assert_eq!(degraded.complete_at(ts(46)).kind(), FrameDeliveryKind::Late);
}

#[test]
fn engine_application_binds_delivery_target_snapshot_and_same_instant_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");
    let demand = engine.pending_frame_demand().expect("demand");
    let delivery = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready)
        .complete_at(ts(10));

    let application = engine.observe_frame_delivery(delivery).expect("application");
    let phase = application.clock_phase().expect("clock phase");

    assert!(application.accepted());
    assert_eq!(application.delivery(), delivery);
    assert_eq!(application.demand(), Some(demand));
    assert_eq!(application.snapshot(), engine.snapshot());
    assert_eq!(phase.epoch(), demand.epoch);
    assert_eq!(phase.master(), ClockMaster::Synthetic);
    assert_eq!(phase.observed_at(), delivery.completed_at());
    assert_eq!(phase.phase_ns(), 10_000_000);
    assert_eq!(phase.uncertainty_ns(), 0);
}

fn ts(ms: u64) -> MonotonicTimestamp {
    MonotonicTimestamp::from_duration(Duration::from_millis(ms))
}

fn audio_observation(
    engine: &PlaybackEngine,
    consumed_frames: u64,
    observed_at: MonotonicTimestamp,
) -> AudioDeviceClockObservation {
    AudioDeviceClockObservation {
        epoch: engine.snapshot().epoch,
        stream_generation: 7,
        sample_rate: 48_000,
        consumed_frames,
        media_anchor: AudioSamplePosition::new(
            0,
            AudioSampleRate::new(48_000).expect("sample rate"),
        ),
        observed_at,
        grade: AudioClockObservationGrade::CallbackConsumptionEstimate,
        estimated_latency_frames: u32::try_from(consumed_frames.min(1_000))
            .expect("bounded latency"),
        uncertainty_frames: 240,
        clock_offset_ns: None,
        underrun_frames: 0,
        state: AudioDeviceClockState::Running,
    }
}

#[test]
fn authoritative_phase_lowers_directly_to_nearest_audio_sample() {
    let time_base = Rational::new(1_001, 30_000);
    let mut engine = PlaybackEngine::new(time_base, PlaybackPolicy::default()).expect("engine");
    let binding = PlaybackTimelineBinding::new(None, 1, time_base, 100).expect("binding");
    let snapshot = engine
        .seek_timeline(binding, FramePosition::new(1, time_base), ts(0))
        .expect("seek");
    let sample_rate = AudioSampleRate::new(48_000).expect("sample rate");

    let anchor = engine
        .authoritative_audio_sample_position_at(snapshot.epoch, ts(0), sample_rate)
        .expect("audio anchor");

    assert_eq!(anchor.sample(), 1_602);
    assert_eq!(anchor.rate(), sample_rate);
    assert_eq!(
        engine.authoritative_audio_sample_position_at(
            PlaybackEpoch::fixture(99),
            ts(0),
            sample_rate
        ),
        Err(PlaybackError::MismatchedPlaybackEpoch)
    );
}

#[test]
fn active_audio_master_rejects_a_different_output_sample_grid() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("audio handoff");
    let before = engine.snapshot();

    assert_eq!(
        engine.authoritative_audio_sample_position_at(
            before.epoch,
            ts(0),
            AudioSampleRate::new(44_100).expect("other rate"),
        ),
        Err(PlaybackError::MismatchedAudioSampleRate)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn inconsistent_or_negative_audio_anchor_fails_before_engine_mutation() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");
    let before = engine.snapshot();

    let mut mismatched = audio_observation(&engine, 1_000, ts(0));
    mismatched.media_anchor =
        AudioSamplePosition::new(0, AudioSampleRate::new(44_100).expect("mismatched rate"));
    assert_eq!(
        engine.observe_audio_device_clock(mismatched),
        Err(PlaybackError::MismatchedAudioSampleRate)
    );
    assert_eq!(engine.snapshot(), before);

    let mut negative = audio_observation(&engine, 1_000, ts(0));
    negative.media_anchor =
        AudioSamplePosition::new(-1, AudioSampleRate::new(48_000).expect("sample rate"));
    assert_eq!(
        engine.observe_audio_device_clock(negative),
        Err(PlaybackError::InvalidAudioClockPosition)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn handoff_budget_includes_ceil_sample_uncertainty() {
    let sample_rate = AudioSampleRate::new(48_000).expect("sample rate");
    let qualify = |anchor_sample| {
        let mut engine = engine();
        engine.play(100, ts(0)).expect("play");
        engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");
        let mut observation = audio_observation(&engine, 0, ts(0));
        observation.stream_generation = 9;
        observation.media_anchor = AudioSamplePosition::new(anchor_sample, sample_rate);
        observation.estimated_latency_frames = 0;
        engine.observe_audio_device_clock(observation).expect("handoff observation")
    };

    let boundary = qualify(720);
    assert_eq!(boundary.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(
        boundary.audio_handoff.map(|evidence| evidence.proven_phase_error_ns),
        Some(20_000_000)
    );

    let over = qualify(721);
    assert_eq!(over.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(
        over.audio_handoff.map(|evidence| evidence.status),
        Some(AudioClockHandoffStatus::PhaseRejected)
    );
}

#[test]
fn sample_duration_upper_bound_uses_ceil_not_floor() {
    assert_eq!(
        sample_frames_ns_ceil(1, AudioSampleRate::new(3).expect("sample rate")),
        Ok(333_333_334)
    );
}

#[test]
fn audio_master_cannot_be_selected_without_a_real_sample_anchor() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    let before = engine.snapshot();

    assert_eq!(
        engine.complete_priming(ClockMaster::AudioDevice, ts(0)),
        Err(PlaybackError::InvalidAudioClockPosition)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn callback_consumption_drives_audio_device_master_with_interframe_interpolation() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    let anchored = engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    assert_eq!(anchored.clock_master, Some(ClockMaster::AudioDevice));
    engine.tick(ts(40)).unwrap();
    assert_eq!(engine.snapshot().position.frame, 1);

    let advanced = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();
    assert_eq!(advanced.position.frame, 1);
    assert_eq!(advanced.clock_master, Some(ClockMaster::AudioDevice));
}

#[test]
fn audio_clock_advance_refreshes_the_published_frame_demand() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    let previous_sequence = engine.frame_demand().unwrap().sequence;

    let advanced = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();
    let demand = engine.frame_demand().expect("audio-clock demand");

    assert_eq!(advanced.position.frame, 1);
    assert_eq!(demand.target, advanced.position);
    assert_ne!(demand.sequence, previous_sequence);
    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(demand.identity(), FrameDeliveryKind::Ready)
                .complete_at(ts(40))
        )
        .expect("current audio-clock demand delivery")
        .accepted());
}

#[test]
fn fractional_nanosecond_seek_anchor_does_not_regress_on_first_tick() {
    for time_base in [
        Rational::new(1, 30),
        Rational::new(1001, 30000),
        Rational::new(1001, 60000),
    ] {
        let mut engine = PlaybackEngine::new(time_base, PlaybackPolicy::default()).expect("engine");
        engine.seek(FramePosition::new(1, time_base), ts(0)).expect("seek");
        engine.play(100, ts(0)).expect("play");
        engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
        assert_eq!(
            engine.tick(ts(0)).expect("first tick").position.frame,
            1,
            "{time_base:?}"
        );
    }
}

#[test]
fn fractional_nanosecond_terminal_boundary_preserves_the_last_frame() {
    for time_base in [
        Rational::new(1, 30),
        Rational::new(1001, 30000),
        Rational::new(1001, 60000),
        Rational::new(1, 25),
    ] {
        for last in [47, 6_479_999] {
            let mut engine =
                PlaybackEngine::new(time_base, PlaybackPolicy::default()).expect("engine");
            engine.play(last, ts(0)).expect("play");
            engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
            let boundary =
                timeline_frame_boundary_ns(FramePosition::new(last, time_base)).expect("boundary");
            let before =
                MonotonicTimestamp::from_duration(Duration::from_nanos((boundary - 1) as u64));
            let snapshot = engine.tick(before).expect("before boundary");
            assert_ne!(
                snapshot.state,
                TransportState::Ended,
                "{time_base:?} {last}"
            );
            let at = MonotonicTimestamp::from_duration(Duration::from_nanos(boundary as u64));
            let ended = engine.tick(at).expect("at boundary");
            assert_eq!(ended.state, TransportState::Ended);
            assert_eq!(ended.position.frame, last, "{time_base:?}");
            let demand = engine.pending_frame_demand().expect("final still");
            assert_eq!(demand.target.frame, last);
            assert_eq!(demand.deadline, None);
        }
    }
}

#[test]
fn audio_clock_natural_end_publishes_an_untimed_final_demand() {
    let mut engine = engine();
    engine.play(1, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();

    let ended = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();
    let final_demand = engine.pending_frame_demand().expect("final demand");

    assert_eq!(ended.state, TransportState::Ended);
    assert_eq!(ended.clock_master, None);
    assert_eq!(final_demand.target.frame, 1);
    assert_eq!(final_demand.deadline, None);
}

#[test]
fn pause_supersedes_the_running_deadline_with_an_untimed_current_demand() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let running = engine.pending_frame_demand().expect("running demand");
    assert!(running.deadline.is_some());

    let paused = engine.pause(ts(10)).expect("pause");
    let demand = engine.pending_frame_demand().expect("paused demand");

    assert_eq!(paused.state, TransportState::Paused);
    assert_eq!(demand.target, paused.position);
    assert_eq!(demand.deadline, None);
    assert_ne!(demand.sequence, running.sequence);
    assert!(!engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(running.identity(), FrameDeliveryKind::Ready)
                .complete_at(ts(0))
        )
        .expect("superseded running delivery")
        .accepted());
    assert_eq!(
        FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready)
            .complete_at(ts(10_000))
            .kind(),
        FrameDeliveryKind::Ready
    );
}

#[test]
fn explicit_pause_reissues_a_consumed_stable_frame_demand() {
    let mut engine = engine();
    engine.play(2, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let ended = engine.tick(ts(80)).expect("natural end");
    let consumed = engine.pending_frame_demand().expect("final demand");
    assert_eq!(ended.state, TransportState::Ended);
    assert_eq!(consumed.deadline, None);

    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(consumed.identity(), FrameDeliveryKind::Failed)
                .complete_at(ts(80))
        )
        .expect("terminal final-frame delivery")
        .accepted());
    assert!(engine.pending_frame_demand().is_none());

    let paused = engine.pause(ts(80)).expect("idempotent pause");
    let replacement = engine.pending_frame_demand().expect("replacement stable-frame demand");

    assert_eq!(paused.state, TransportState::Ended);
    assert_eq!(replacement.target, paused.position);
    assert_eq!(replacement.deadline, None);
    assert_ne!(replacement.sequence, consumed.sequence);
}

#[test]
fn pause_preserves_natural_end_and_correctness_blockers() {
    let mut ended = engine();
    ended.play(1, ts(0)).unwrap();
    ended.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let natural_end = ended.tick(ts(40)).expect("reach natural end");
    let final_demand = ended.frame_demand().expect("untimed final demand");

    let pause_at_end = ended.pause(ts(50)).expect("idempotent pause at end");
    assert_eq!(pause_at_end.state, TransportState::Ended);
    assert_eq!(pause_at_end.position, natural_end.position);
    assert_eq!(ended.frame_demand(), Some(final_demand));

    let mut blocked = engine();
    blocked.play(100, ts(0)).unwrap();
    blocked.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    blocked
        .observe_frame_delivery(current_delivery(
            &blocked,
            FrameDeliveryKind::Blocked,
            ts(0),
        ))
        .expect("apply correctness blocker");
    let blocked_snapshot = blocked.snapshot();

    let pause_while_blocked = blocked.pause(ts(10)).expect("idempotent pause while blocked");
    assert_eq!(pause_while_blocked.state, TransportState::Blocked);
    assert_eq!(pause_while_blocked.position, blocked_snapshot.position);
    assert_eq!(pause_while_blocked.clock_master, None);
}

#[test]
fn audio_device_loss_hands_off_without_position_jump() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();

    let handoff = engine.audio_device_lost(ts(50)).unwrap();
    assert_eq!(handoff.position.frame, 1);
    assert_eq!(handoff.clock_master, Some(ClockMaster::Synthetic));

    let continued = engine.tick(ts(90)).unwrap();
    assert_eq!(continued.position.frame, 2);
}

#[test]
fn invalid_final_audio_observation_cannot_block_confirmed_device_loss() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("qualify stream generation 7");
    let mut invalid_final = audio_observation(&engine, 1_960, ts(20));
    invalid_final.sample_rate = 44_100;

    let application = engine
        .audio_device_lost_with_final_observation(7, Some(invalid_final), ts(20))
        .expect("mandatory loss handoff");

    assert!(!application.final_observation_applied());
    assert_eq!(
        application.final_observation(),
        FinalAudioObservationStatus::Invalid(PlaybackError::MismatchedAudioSampleRate)
    );
    assert_eq!(application.snapshot(), engine.snapshot());
    assert_eq!(
        application.snapshot().clock_master,
        Some(ClockMaster::Synthetic)
    );
    assert_eq!(engine.monotonic_high_water(), ts(20));
}

#[test]
fn device_loss_classifies_the_frozen_sample_without_replaying_old_clock_work() {
    use FinalAudioObservationStatus as Status;

    let mut base = engine();
    let old_epoch = base.snapshot().epoch;
    base.play(100, ts(0)).unwrap();
    base.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let initial = audio_observation(&base, 1_000, ts(10));
    let stream = initial.stream_generation;
    let alternate = stream + 1;
    let mut inactive = base.clone();
    base.observe_audio_device_clock(initial).unwrap();
    let final_sample = audio_observation(&base, 1_480, ts(20));
    let retire = |engine: &mut PlaybackEngine, id, sample| {
        engine.audio_device_lost_with_final_observation(id, sample, ts(20)).unwrap()
    };
    let inactive_loss = retire(&mut inactive, stream, Some(final_sample));
    assert_eq!(inactive_loss.final_observation(), Status::NoAudioMaster);
    let omitted = retire(&mut base.clone(), stream, None);
    assert_eq!(omitted.final_observation(), Status::Absent);
    assert_eq!(
        omitted.snapshot().clock_master,
        Some(ClockMaster::Synthetic)
    );
    for (id, sample, expected) in [
        (alternate, final_sample, Status::DifferentStream),
        (
            stream,
            AudioDeviceClockObservation { stream_generation: alternate, ..final_sample },
            Status::DifferentStream,
        ),
        (
            stream,
            AudioDeviceClockObservation { epoch: old_epoch, ..final_sample },
            Status::Invalid(PlaybackError::MismatchedPlaybackEpoch),
        ),
        (
            stream,
            AudioDeviceClockObservation { observed_at: ts(9), ..final_sample },
            Status::Stale,
        ),
        (
            stream,
            AudioDeviceClockObservation { observed_at: ts(21), ..final_sample },
            Status::AfterLoss,
        ),
    ] {
        let mut engine = base.clone();
        let loss = retire(&mut engine, id, Some(sample));
        assert_eq!(loss.final_observation(), expected);
        assert_eq!(loss.snapshot(), omitted.snapshot());
        assert_eq!(engine.monotonic_high_water(), ts(20));
    }
    for sample in [initial, final_sample] {
        let loss = retire(&mut base.clone(), stream, Some(sample));
        assert!(loss.final_observation_applied());
        assert_eq!(loss.snapshot().audio_clock_observation, Some(sample));
        assert_eq!(loss.snapshot().clock_master, Some(ClockMaster::Synthetic));
    }
}

#[test]
fn headless_seek_device_and_delayed_presentation_fault_sequence_stays_continuous() {
    let mut engine = engine();
    engine.play(200, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    assert_eq!(
        engine.snapshot().clock_master,
        Some(ClockMaster::AudioDevice)
    );

    let stale_ticket = FramePresentationTicket::for_demand(
        engine.pending_frame_demand().expect("pre-seek demand"),
        FramePresentationQuality::Ready,
    );
    engine.seek(FramePosition::new(12, Rational::new(1, 25)), ts(40)).unwrap();
    let post_seek = engine.pending_frame_demand().expect("post-seek demand");
    assert_ne!(stale_ticket.identity(), post_seek.identity());
    assert!(!engine
        .observe_frame_delivery(stale_ticket.complete_at(ts(45)))
        .expect("stale completion is a non-authoritative fact")
        .accepted());

    engine.complete_priming(ClockMaster::Synthetic, ts(40)).unwrap();
    let mut recovered_audio = audio_observation(&engine, 0, ts(40));
    recovered_audio.stream_generation = 8;
    recovered_audio.media_anchor =
        AudioSamplePosition::new(23_040, AudioSampleRate::new(48_000).expect("sample rate"));
    recovered_audio.estimated_latency_frames = 0;
    engine.observe_audio_device_clock(recovered_audio).unwrap();
    assert_eq!(
        engine.snapshot().clock_master,
        Some(ClockMaster::AudioDevice)
    );

    let before_loss = engine.snapshot().position;
    engine.audio_device_lost(ts(50)).unwrap();
    assert_eq!(engine.snapshot().clock_master, Some(ClockMaster::Synthetic));
    assert!(engine.snapshot().position.frame >= before_loss.frame);
    let continued = engine.tick(ts(90)).unwrap();
    assert!(continued.position.frame >= before_loss.frame);

    let delayed_ticket = FramePresentationTicket::for_demand(
        engine.pending_frame_demand().expect("synthetic-clock demand"),
        FramePresentationQuality::Ready,
    );
    let deadline = delayed_ticket.deadline().expect("playing demand deadline");
    let completed_at = deadline.saturating_add(Duration::from_millis(1));
    let delivery = delayed_ticket.complete_at(completed_at);
    assert_eq!(
        delivery.kind(),
        FrameDeliveryKind::Degraded,
        "a delivery inside the late-presentation grace is presented degraded rather than dropped"
    );
    assert!(engine
        .observe_frame_delivery(delivery)
        .expect("current delayed presentation remains an accepted terminal fact")
        .accepted());
    assert_eq!(engine.snapshot().clock_master, Some(ClockMaster::Synthetic));

    let beyond_grace =
        delayed_ticket.complete_at(deadline.saturating_add(Duration::from_millis(60)));
    assert_eq!(
        beyond_grace.kind(),
        FrameDeliveryKind::Late,
        "a delivery beyond the late-presentation grace remains Late"
    );
}

#[test]
fn audio_device_loss_refreshes_demand_when_handoff_crosses_a_frame_boundary() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    let previous_sequence = engine.frame_demand().unwrap().sequence;

    let handoff = engine.audio_device_lost(ts(80)).unwrap();
    let demand = engine.frame_demand().expect("handoff demand");

    assert_eq!(handoff.position.frame, 2);
    assert_eq!(demand.target, handoff.position);
    assert_ne!(demand.sequence, previous_sequence);
}

#[test]
fn transient_audio_uncertainty_preserves_subframe_phase_and_can_reacquire() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_960, ts(20)))
        .unwrap();

    let mut uncertain = audio_observation(&engine, 2_680, ts(35));
    uncertain.uncertainty_frames = 3_000;
    let fallback = engine.observe_audio_device_clock(uncertain).unwrap();
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(fallback.position.frame, 0);

    let reacquired = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();
    assert_eq!(reacquired.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(engine.tick(ts(45)).unwrap().position.frame, 1);
}

#[test]
fn transient_stale_callback_keeps_audio_master_within_grace() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_960, ts(20)))
        .unwrap();

    let mut uncertain = audio_observation(&engine, 1_960, ts(80));
    uncertain.state = AudioDeviceClockState::Uncertain;
    let held = engine.observe_audio_device_clock(uncertain).unwrap();
    assert_eq!(held.clock_master, Some(ClockMaster::AudioDevice));

    // A fresh callback catches up the exact count to 100 ms. Returning only
    // 40 ms of samples here would be an impossible 60 ms phase regression.
    let resumed = engine
        .observe_audio_device_clock(audio_observation(&engine, 5_800, ts(100)))
        .unwrap();
    assert_eq!(resumed.clock_master, Some(ClockMaster::AudioDevice));
}

#[test]
fn prolonged_callback_uncertainty_hands_off_to_synthetic() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();

    let mut uncertain = audio_observation(&engine, 1_000, ts(60));
    uncertain.state = AudioDeviceClockState::Uncertain;
    engine.observe_audio_device_clock(uncertain).unwrap();
    uncertain.observed_at = ts(1_061);
    let fallback = engine.observe_audio_device_clock(uncertain).unwrap();

    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
}

#[test]
fn impossible_callback_counter_slope_falls_back_without_position_jump() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();

    let fallback = engine
        .observe_audio_device_clock(audio_observation(&engine, 49_000, ts(10)))
        .unwrap();

    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(fallback.position.frame, 0);
    assert_eq!(engine.tick(ts(40)).unwrap().position.frame, 1);
}

#[test]
fn decreasing_callback_position_falls_back_to_synthetic() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(40)))
        .unwrap();

    let fallback = engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(50)))
        .unwrap();

    assert_eq!(fallback.position.frame, 1);
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(engine.tick(ts(90)).unwrap().position.frame, 2);
}

#[test]
fn latency_estimate_jitter_at_callback_boundary_keeps_audio_clock_authority() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    let mut before_boundary = audio_observation(&engine, 1_100, ts(20));
    before_boundary.estimated_latency_frames = 100;
    before_boundary.uncertainty_frames = 512;
    let acquired = engine.observe_audio_device_clock(before_boundary).unwrap();
    assert_eq!(acquired.clock_master, Some(ClockMaster::AudioDevice));

    // The exact callback counter advanced by one 512-frame block. The host's
    // refreshed latency estimate grew by 514 frames, so the derived point
    // estimate moved back by two frames while both uncertainty intervals still
    // overlap. This is ordinary callback-boundary sampling, not device loss.
    let mut after_boundary = audio_observation(&engine, 1_612, ts(30));
    after_boundary.estimated_latency_frames = 614;
    after_boundary.uncertainty_frames = 512;
    let retained = engine.observe_audio_device_clock(after_boundary).unwrap();

    assert_eq!(retained.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(retained.position.frame, acquired.position.frame);
}

#[test]
fn refreshed_audio_point_cannot_rewind_an_already_extrapolated_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    let mut initial = audio_observation(&engine, 1_000, ts(0));
    initial.uncertainty_frames = 512;
    engine.observe_audio_device_clock(initial).expect("acquire audio");
    assert_eq!(
        engine.tick(ts(40)).expect("advance old observation").position.frame,
        1
    );

    let mut refreshed = audio_observation(&engine, 2_680, ts(40));
    refreshed.uncertainty_frames = 512;
    let retained = engine.observe_audio_device_clock(refreshed).expect("refresh audio");
    assert_eq!(retained.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(engine.tick(ts(40)).expect("same instant").position.frame, 1);
    let sample = engine
        .authoritative_audio_sample_position_at(
            retained.epoch,
            ts(40),
            AudioSampleRate::new(48_000).expect("sample rate"),
        )
        .expect("continuous phase");
    assert_eq!(sample.sample(), 1_920);
    assert_eq!(
        engine.audio_device_anchor.expect("retained anchor").last_uncertainty_frames,
        752
    );
}

#[test]
fn device_clock_comparison_uses_correlation_across_unobserved_callbacks() {
    for direction in [-1_i64, 1] {
        let mut engine = engine();
        engine.policy.max_audio_clock_uncertainty = Duration::from_millis(5);
        engine.play(100, ts(0)).unwrap();
        engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
        let mut first = audio_observation(&engine, 1_000, ts(0));
        first.uncertainty_frames = 2;
        first.clock_offset_ns = Some(-1_000_000);
        assert_eq!(
            engine.observe_audio_device_clock(first).unwrap().clock_master,
            Some(ClockMaster::AudioDevice)
        );

        // The reader misses the callback where the correlation changed by
        // 24 frames. Current local precision remains two frames.
        let delta_frames = 720 + direction * 24;
        let mut next = audio_observation(&engine, 1_000 + delta_frames as u64, ts(15));
        next.uncertainty_frames = 2;
        next.clock_offset_ns = first.clock_offset_ns.map(|offset| offset + direction * 500_000);

        let mut no_correlation = engine.clone();
        let mut unpaired = next;
        unpaired.clock_offset_ns = None;
        assert_eq!(
            no_correlation.observe_audio_device_clock(unpaired).unwrap().clock_master,
            Some(ClockMaster::Synthetic)
        );

        let mut wrong_direction = engine.clone();
        unpaired.clock_offset_ns = first.clock_offset_ns.map(|offset| offset - direction * 500_000);
        assert_eq!(
            wrong_direction.observe_audio_device_clock(unpaired).unwrap().clock_master,
            Some(ClockMaster::Synthetic)
        );

        let mut discontinuous = engine.clone();
        let limit_ns = i64::try_from(engine.policy.max_audio_clock_uncertainty.as_nanos()).unwrap();
        unpaired.clock_offset_ns = first.clock_offset_ns.map(|offset| offset + limit_ns + 1);
        assert_eq!(
            discontinuous.observe_audio_device_clock(unpaired).unwrap().audio_clock_fallback,
            Some(AudioClockFallbackReason::UncertaintyLimitExceeded)
        );
        assert_eq!(
            engine.observe_audio_device_clock(next).unwrap().clock_master,
            Some(ClockMaster::AudioDevice)
        );
    }
}

#[test]
fn slower_audio_device_does_not_accumulate_wall_clock_phase_correction() {
    let mut engine = engine();
    engine.play(100_000, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    let sample_rate = AudioSampleRate::new(48_000).expect("sample rate");
    let mut initial = audio_observation(&engine, 1_000, ts(0));
    initial.uncertainty_frames = 512;
    engine.observe_audio_device_clock(initial).expect("acquire audio");

    // A physical device may differ from the host monotonic clock by a few
    // parts per million. Over thirty minutes, 10 ppm is 18 ms: larger than
    // one callback's uncertainty, but no single callback is implausible.
    let mut previous_sample = 0;
    for frame in 1..=54_000_u64 {
        let observed_at =
            MonotonicTimestamp::from_duration(Duration::from_nanos(frame * 1_000_000_000 / 30));
        engine.tick(observed_at).expect("advance between callbacks");
        let nominal_frames = frame * 1_600;
        let device_frames = nominal_frames - nominal_frames / 100_000;
        let mut observation = audio_observation(&engine, 1_000 + device_frames, observed_at);
        observation.uncertainty_frames = 512;
        let snapshot = engine.observe_audio_device_clock(observation).expect("observe device");
        assert_eq!(snapshot.clock_master, Some(ClockMaster::AudioDevice));
        let sample = engine
            .authoritative_audio_sample_position_at(snapshot.epoch, observed_at, sample_rate)
            .expect("monotonic device phase")
            .sample();
        assert!(sample >= previous_sample);
        previous_sample = sample;
    }

    assert!(
        engine.audio_device_anchor.expect("device anchor").last_uncertainty_frames <= 514,
        "wall-clock extrapolation must not feed its error back into the device sample"
    );
}

#[test]
fn author_revision_replaces_pending_and_consumed_stills_at_the_same_coordinate() {
    for completed in [false, true] {
        let mut engine = engine();
        engine
            .seek_timeline(
                timeline_binding(100),
                FramePosition::new(4, Rational::new(1, 25)),
                ts(0),
            )
            .unwrap();
        let old = engine.frame_demand().unwrap();
        if completed {
            engine
                .observe_frame_delivery(current_delivery(&engine, FrameDeliveryKind::Ready, ts(0)))
                .unwrap();
        }
        let snapshot = engine.snapshot();
        let binding = PlaybackTimelineBinding::new(None, 2, Rational::new(1, 25), 100).unwrap();
        assert_eq!(engine.revise_timeline(binding, ts(1)).unwrap(), snapshot);
        let new = engine.pending_frame_demand().unwrap();
        assert_eq!(new.timeline_revision, 2);
        assert_eq!(new.target, old.target);
        assert_eq!(new.deadline, None);
        assert_ne!(new.identity(), old.identity());
        assert!(!engine
            .observe_frame_delivery(
                FrameDeliveryCandidate::for_demand(old.identity(), FrameDeliveryKind::Ready)
                    .complete_at(ts(2))
            )
            .unwrap()
            .accepted());
        assert_eq!(engine.pending_frame_demand(), Some(new));
    }
}

#[test]
fn author_revision_preserves_running_clock_phase_and_never_extends_deadlines() {
    for priming in [false, true] {
        let mut engine = engine();
        engine
            .play_timeline(
                timeline_binding(100),
                FramePosition::new(0, Rational::new(1, 25)),
                ts(0),
            )
            .unwrap();
        if !priming {
            engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
        }
        let mut control = engine.clone();
        let old = engine.frame_demand().unwrap();
        let before = engine.snapshot();
        let binding = PlaybackTimelineBinding::new(None, 2, Rational::new(1, 25), 100).unwrap();
        assert_eq!(engine.revise_timeline(binding, ts(10)).unwrap(), before);
        let new = engine.pending_frame_demand().unwrap();
        assert_eq!(new.deadline, old.deadline);
        assert_eq!(new.timeline_revision, 2);
        assert_ne!(new.identity(), old.identity());
        let later = if priming { ts(500) } else { ts(45) };
        assert_eq!(engine.tick(later).unwrap(), control.tick(later).unwrap());
    }
}

#[test]
fn dependency_edit_with_unchanged_root_revision_still_invalidates_picture() {
    let mut engine = engine();
    engine
        .seek_timeline(
            timeline_binding(100),
            FramePosition::new(4, Rational::new(1, 25)),
            ts(0),
        )
        .unwrap();
    let old = engine.frame_demand().unwrap();
    engine.revise_timeline(timeline_binding(100), ts(1)).unwrap();
    let new = engine.pending_frame_demand().unwrap();
    assert_eq!(new.timeline_revision, old.timeline_revision);
    assert_ne!(new.identity(), old.identity());
}

#[test]
fn invalid_author_binding_preserves_entire_current_demand_and_clock() {
    let mut engine = engine();
    engine
        .seek_timeline(
            timeline_binding(100),
            FramePosition::new(4, Rational::new(1, 25)),
            ts(0),
        )
        .unwrap();
    let before = engine.snapshot();
    let demand = engine.frame_demand();
    for (binding, expected) in [
        (
            PlaybackTimelineBinding::new(Some(SequenceId::new()), 2, Rational::new(1, 25), 100)
                .unwrap(),
            PlaybackError::MismatchedTimelineSequence,
        ),
        (
            PlaybackTimelineBinding::new(None, 2, Rational::new(1, 30), 100).unwrap(),
            PlaybackError::MismatchedTimelineTimeBase,
        ),
        (
            PlaybackTimelineBinding::new(None, 2, Rational::new(1, 25), 3).unwrap(),
            PlaybackError::InvalidTimelineExtent,
        ),
    ] {
        assert_eq!(engine.revise_timeline(binding, ts(1)), Err(expected));
        assert_eq!(engine.snapshot(), before);
        assert_eq!(engine.frame_demand(), demand);
        assert_eq!(engine.monotonic_high_water(), ts(0));
        assert_eq!(engine.timeline_revision(), 1);
    }
}

#[test]
fn output_retirement_renews_pending_and_consumed_still_tickets_without_seeking() {
    for completed in [false, true] {
        let mut engine = engine();
        engine
            .seek_timeline(
                timeline_binding(100),
                FramePosition::new(4, Rational::new(1, 25)),
                ts(0),
            )
            .expect("seek still");
        let old = engine.frame_demand().expect("original still");
        if completed {
            engine
                .observe_frame_delivery(current_delivery(&engine, FrameDeliveryKind::Ready, ts(0)))
                .expect("present original");
        }
        let before = engine.snapshot();
        let renewed = engine
            .renew_still_frame_demand_after_output_retirement(ts(1))
            .expect("retired output")
            .expect("fresh still");
        assert_eq!(engine.snapshot(), before);
        assert_ne!(renewed.identity(), old.identity());
        assert_eq!(renewed.kind, FrameDemandKind::PersistentStill);
        assert_eq!(renewed.deadline, None);
        assert_eq!(engine.pending_frame_demand(), Some(renewed));
        let old_delivery =
            FrameDeliveryCandidate::for_demand(old.identity(), FrameDeliveryKind::Ready)
                .complete_at(ts(2));
        assert!(!engine
            .observe_frame_delivery(old_delivery)
            .expect("reject old ticket")
            .accepted());
        assert_eq!(engine.pending_frame_demand(), Some(renewed));
    }
}

#[test]
fn still_output_retirement_never_renews_a_timed_playback_deadline() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    let before = engine.frame_demand();
    let snapshot = engine.snapshot();
    assert_eq!(
        engine
            .renew_still_frame_demand_after_output_retirement(ts(1))
            .expect("ignore timed"),
        None
    );
    assert_eq!(engine.frame_demand(), before);
    assert_eq!(engine.snapshot(), snapshot);
}

#[test]
fn uncertain_audio_cannot_hide_counter_or_anchor_lifecycle_violations() {
    for violation in 0..3 {
        let mut engine = engine();
        engine.play(100, ts(0)).expect("play");
        engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
        engine
            .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
            .expect("acquire audio");
        let mut observation = audio_observation(&engine, 1_000, ts(10));
        observation.state = AudioDeviceClockState::Uncertain;
        match violation {
            0 => observation.consumed_frames = 999,
            1 => {
                observation.media_anchor = AudioSamplePosition::new(
                    48_000,
                    AudioSampleRate::new(48_000).expect("sample rate"),
                )
            }
            _ => observation.stream_generation += 1,
        }
        let rejected = engine.observe_audio_device_clock(observation).expect("fail closed");
        assert_eq!(
            rejected.clock_master,
            Some(ClockMaster::Synthetic),
            "violation {violation}"
        );
        assert_eq!(rejected.position.frame, 0);
    }
}

#[test]
fn audio_phase_clamp_cannot_hide_error_beyond_the_existing_policy() {
    let mut engine = engine();
    engine.policy.max_audio_clock_uncertainty = Duration::from_millis(12);
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    let mut initial = audio_observation(&engine, 1_000, ts(0));
    initial.uncertainty_frames = 512;
    engine.observe_audio_device_clock(initial).expect("acquire audio");
    engine.tick(ts(40)).expect("advance old observation");
    let mut refreshed = audio_observation(&engine, 2_680, ts(40));
    refreshed.uncertainty_frames = 512;
    let fallback = engine.observe_audio_device_clock(refreshed).expect("refresh audio");
    // The raw 10.667 ms estimate is admitted, but its 5 ms displacement is not
    // free precision: the corrected 15.667 ms bound exceeds this 12 ms policy.
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(engine.tick(ts(40)).expect("same instant").position.frame, 1);
}

#[test]
fn audio_refresh_outside_phase_uncertainty_fails_closed_without_rewind() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("acquire audio");
    assert_eq!(
        engine.tick(ts(80)).expect("advance old observation").position.frame,
        2
    );
    let fallback = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_920, ts(80)))
        .expect("reject impossible slow device slope");
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(engine.tick(ts(80)).expect("same instant").position.frame, 2);
}

#[test]
fn changed_media_anchor_cannot_reuse_active_callback_consumption() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();

    let mut reanchored = audio_observation(&engine, 2_920, ts(40));
    reanchored.media_anchor =
        AudioSamplePosition::new(48_000, AudioSampleRate::new(48_000).expect("sample rate"));
    let fallback = engine.observe_audio_device_clock(reanchored).unwrap();

    assert_eq!(fallback.position.frame, 1);
    assert_eq!(fallback.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(engine.tick(ts(80)).unwrap().position.frame, 2);
}

#[test]
fn uncertain_audio_observation_cannot_claim_audio_device_master() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let mut observation = audio_observation(&engine, 1_000, ts(0));
    observation.uncertainty_frames = 3_000;

    let snapshot = engine.observe_audio_device_clock(observation).unwrap();

    assert_eq!(snapshot.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(engine.tick(ts(40)).unwrap().position.frame, 1);
}

#[test]
fn subframe_aligned_audio_handoff_uses_continuous_synthetic_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    assert_eq!(engine.tick(ts(39)).unwrap().position.frame, 0);
    let mut observation = audio_observation(&engine, 1_872, ts(39));
    observation.stream_generation = 8;
    observation.media_anchor =
        AudioSamplePosition::new(0, AudioSampleRate::new(48_000).expect("sample rate"));
    observation.estimated_latency_frames = 0;

    let accepted = engine.observe_audio_device_clock(observation).unwrap();

    assert_eq!(accepted.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(
        accepted.audio_handoff,
        Some(AudioClockHandoffEvidence {
            stream_generation: 8,
            phase_error_ns: 0,
            uncertainty_ns: 5_000_000,
            proven_phase_error_ns: 5_000_000,
            status: AudioClockHandoffStatus::Accepted,
        })
    );
}

#[test]
fn behind_audio_handoff_cannot_rewind_forward_transport_on_the_next_tick() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    assert_eq!(engine.tick(ts(45)).unwrap().position.frame, 1);

    // The measured device point is 39 ms: six milliseconds behind the
    // authoritative Synthetic phase, with five milliseconds of sampled
    // uncertainty. The proven 11 ms handoff error is inside the 20 ms policy.
    let handed_off = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_872, ts(45)))
        .expect("behind but qualified audio handoff");
    assert_eq!(handed_off.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(handed_off.position.frame, 1);
    assert_eq!(
        handed_off.audio_handoff,
        Some(AudioClockHandoffEvidence {
            stream_generation: 7,
            phase_error_ns: -6_000_000,
            uncertainty_ns: 5_000_000,
            proven_phase_error_ns: 11_000_000,
            status: AudioClockHandoffStatus::Accepted,
        })
    );

    assert_eq!(
        engine.tick(ts(45)).unwrap().position.frame,
        1,
        "the accepted Audio Device anchor must preserve forward phase continuity"
    );
}

#[test]
fn handoff_phase_correction_cannot_exceed_clock_uncertainty_policy() {
    let policy = PlaybackPolicy {
        max_audio_clock_uncertainty: Duration::from_millis(10),
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    assert_eq!(engine.tick(ts(45)).unwrap().position.frame, 1);

    let rejected = engine
        .observe_audio_device_clock(audio_observation(&engine, 2_872, ts(45)))
        .expect("bounded fail-closed handoff");

    assert_eq!(rejected.position.frame, 1);
    assert_eq!(rejected.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(
        rejected.audio_handoff.map(|evidence| evidence.status),
        Some(AudioClockHandoffStatus::PhaseRejected)
    );
    assert_eq!(
        rejected.audio_clock_fallback,
        Some(AudioClockFallbackReason::CorrectedUncertaintyLimitExceeded)
    );
}

#[test]
fn out_of_phase_new_stream_is_rejected_without_reanchoring_synthetic_time() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine.tick(ts(80)).unwrap();
    let mut observation = audio_observation(&engine, 1_000, ts(80));
    observation.stream_generation = 8;
    observation.media_anchor =
        AudioSamplePosition::new(0, AudioSampleRate::new(48_000).expect("sample rate"));
    observation.estimated_latency_frames = 0;

    let rejected = engine.observe_audio_device_clock(observation).unwrap();

    assert_eq!(rejected.position.frame, 2);
    assert_eq!(rejected.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(
        rejected.audio_handoff.map(|evidence| evidence.status),
        Some(AudioClockHandoffStatus::PhaseRejected)
    );
    assert_eq!(engine.tick(ts(120)).unwrap().position.frame, 3);
}

#[test]
fn aligned_reprimed_stream_can_take_master_after_phase_rejection() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine.tick(ts(80)).unwrap();
    let mut rejected = audio_observation(&engine, 1_000, ts(80));
    rejected.stream_generation = 8;
    rejected.media_anchor =
        AudioSamplePosition::new(0, AudioSampleRate::new(48_000).expect("sample rate"));
    rejected.estimated_latency_frames = 0;
    engine.observe_audio_device_clock(rejected).unwrap();

    let mut aligned = audio_observation(&engine, 1_000, ts(90));
    aligned.stream_generation = 9;
    aligned.media_anchor =
        AudioSamplePosition::new(3_320, AudioSampleRate::new(48_000).expect("sample rate"));
    aligned.estimated_latency_frames = 0;
    let accepted = engine.observe_audio_device_clock(aligned).unwrap();

    assert_eq!(accepted.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(
        accepted.audio_handoff.map(|evidence| evidence.status),
        Some(AudioClockHandoffStatus::Accepted)
    );
    assert!(accepted.audio_handoff.is_some_and(|evidence| {
        evidence.phase_error_ns.unsigned_abs()
            <= PlaybackPolicy::default().max_audio_handoff_phase_error.as_nanos() as u64
    }));
}

fn engine() -> PlaybackEngine {
    PlaybackEngine::new(Rational::new(1, 25), PlaybackPolicy::default()).unwrap()
}

fn timeline_binding(end_frame: i64) -> PlaybackTimelineBinding {
    PlaybackTimelineBinding::new(None, 1, Rational::new(1, 25), end_frame).unwrap()
}

fn current_delivery(
    engine: &PlaybackEngine,
    kind: FrameDeliveryKind,
    completed_at: MonotonicTimestamp,
) -> FrameDelivery {
    let demand = engine.frame_demand().expect("active frame demand");
    FrameDeliveryCandidate::for_demand(demand.identity(), kind).complete_at(completed_at)
}

fn video_preroll(
    engine: &PlaybackEngine,
    ready_media_frames: usize,
    preservable_media_frames: usize,
) -> VideoPrerollObservation {
    VideoPrerollObservation {
        demand: engine.frame_demand().expect("active frame demand").identity(),
        ready_media_frames,
        preservable_media_frames,
        bounded_cold_activation_ready: true,
        presentation_successor: VideoPrerollSuccessor::Ready,
    }
}

#[test]
fn priming_holds_then_synthetic_clock_advances_exact_frames() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    assert_eq!(engine.tick(ts(400)).unwrap().position.frame, 0);

    engine.complete_priming(ClockMaster::Synthetic, ts(400)).unwrap();
    assert_eq!(engine.tick(ts(440)).unwrap().position.frame, 1);
    assert_eq!(engine.tick(ts(800)).unwrap().position.frame, 10);
}

#[test]
fn priming_deadline_remains_independent_from_media_frame_boundaries() {
    let mut engine = engine();
    engine.play(100, ts(10)).unwrap();
    let priming = engine.pending_frame_demand().expect("priming demand");
    assert_eq!(priming.deadline, Some(ts(1510)));

    engine.tick(ts(200)).unwrap();
    assert_eq!(engine.pending_frame_demand(), Some(priming));

    engine.complete_priming(ClockMaster::Synthetic, ts(200)).unwrap();
    let running = engine.pending_frame_demand().expect("running demand");
    assert_eq!(running.deadline, Some(ts(220)));
}

#[test]
fn terminal_late_priming_demand_still_exposes_fallback_and_next_frame_wakes() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let priming = engine.pending_frame_demand().expect("priming demand");
    assert_eq!(priming.deadline, Some(ts(1500)));

    let late = FrameDeliveryCandidate::for_demand(priming.identity(), FrameDeliveryKind::Late)
        .complete_at(ts(250));
    assert!(engine.observe_frame_delivery(late).unwrap().accepted());
    assert_eq!(engine.snapshot().state, TransportState::Priming);
    assert!(engine.pending_frame_demand().is_none());
    assert_eq!(
        engine.time_until_next_wake(ts(250)).unwrap(),
        Some(Duration::from_millis(1250))
    );

    assert_eq!(
        engine.tick(ts(1499)).unwrap().state,
        TransportState::Priming
    );
    let fallback = engine.tick(ts(1500)).unwrap();
    assert_eq!(fallback.state, TransportState::Playing);
    assert_eq!(fallback.position.frame, 0);
    assert_eq!(
        engine.time_until_next_wake(ts(1500)).unwrap(),
        Some(Duration::from_millis(40))
    );

    let advanced = engine.tick(ts(1540)).unwrap();
    assert_eq!(advanced.position.frame, 1);
    let next = engine.pending_frame_demand().expect("next-frame demand");
    assert_ne!(next.identity(), priming.identity());
    assert_eq!(next.target.frame, 1);
}

#[test]
fn presented_current_frame_waits_for_bounded_video_preroll() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();

    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    assert_eq!(engine.snapshot().state, TransportState::Priming);
    assert!(engine.frame_demand().is_some());
    assert!(engine.pending_frame_demand().is_none());

    assert!(engine.observe_video_preroll(video_preroll(&engine, 1, 1), ts(17)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
    assert_eq!(engine.snapshot().clock_master, Some(ClockMaster::Synthetic));
    let next_deadline = ts(17).saturating_add(
        engine.time_until_next_wake(ts(17)).unwrap().expect("playing frame deadline"),
    );
    assert_eq!(next_deadline, ts(57));
}

#[test]
fn presented_current_frame_cannot_bypass_observed_preroll_at_fallback_deadline() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();

    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    assert!(!engine.observe_video_preroll(video_preroll(&engine, 0, 8), ts(17)).unwrap());

    assert_eq!(
        engine.tick(ts(1500)).unwrap().state,
        TransportState::Priming
    );
    assert_eq!(engine.next_wake(ts(1500)).unwrap(), None);

    assert!(engine.observe_video_preroll(video_preroll(&engine, 8, 8), ts(1600)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
}

#[test]
fn presented_current_frame_waits_for_physical_presentation_successor() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    let mut observation = video_preroll(&engine, 8, 8);
    observation.presentation_successor = VideoPrerollSuccessor::Pending;

    assert!(!engine.observe_video_preroll(observation, ts(17)).unwrap());
    assert_eq!(
        engine.tick(ts(1500)).unwrap().state,
        TransportState::Priming
    );
    assert_eq!(engine.next_wake(ts(1500)).unwrap(), None);

    observation.presentation_successor = VideoPrerollSuccessor::Ready;
    assert!(engine.observe_video_preroll(observation, ts(1510)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
}

#[test]
fn unavailable_successor_uses_original_fallback_without_claiming_readiness() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let demand = engine.frame_demand().unwrap();
    let deadline = demand.deadline.unwrap();
    let mut observation = video_preroll(&engine, 1, 1);
    observation.presentation_successor = VideoPrerollSuccessor::Unavailable;

    assert!(engine
        .observe_frame_delivery(current_delivery(&engine, FrameDeliveryKind::Ready, ts(1)))
        .unwrap()
        .accepted());
    assert!(!engine.observe_video_preroll(observation, ts(2)).unwrap());
    // A later poll without new physical evidence cannot reopen the wait.
    observation.presentation_successor = VideoPrerollSuccessor::Pending;
    assert!(!engine.observe_video_preroll(observation, ts(3)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Priming);
    assert_eq!(
        engine.tick(deadline).unwrap().state,
        TransportState::Playing
    );
    assert_eq!(engine.snapshot().position, demand.target);
    assert!(engine.pending_frame_demand().is_none());
}

#[test]
fn presented_current_frame_waits_for_bounded_cold_source_activation() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    let mut observation = video_preroll(&engine, 8, 8);
    observation.bounded_cold_activation_ready = false;

    assert!(!engine.observe_video_preroll(observation, ts(17)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Priming);
    assert_eq!(engine.next_wake(ts(1500)).unwrap(), None);

    observation.bounded_cold_activation_ready = true;
    assert!(engine.observe_video_preroll(observation, ts(1510)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
}

#[test]
fn presented_current_without_a_preroll_observation_retains_deadline_fallback() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();

    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());

    assert_eq!(
        engine.tick(ts(1500)).unwrap().state,
        TransportState::Playing
    );
}

#[test]
fn video_preroll_cannot_start_before_current_frame_is_presented() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();

    assert!(!engine.observe_video_preroll(video_preroll(&engine, 1, 1), ts(5)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Priming);

    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(17));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
    let next_deadline = ts(17).saturating_add(
        engine.time_until_next_wake(ts(17)).unwrap().expect("playing frame deadline"),
    );
    assert_eq!(next_deadline, ts(57));
}

#[test]
fn no_available_future_media_releases_presented_current_frame() {
    let mut engine = engine();
    engine.play(0, ts(0)).unwrap();
    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(5));
    engine.observe_frame_delivery(delivery).unwrap();

    assert!(engine.observe_video_preroll(video_preroll(&engine, 0, 0), ts(17)).unwrap());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
}

#[test]
fn observed_priming_reanchor_preserves_fractional_frame_boundary() {
    let frame_duration = Duration::from_nanos(33_366_667);
    let mut engine =
        PlaybackEngine::new(Rational::new(1001, 30000), PlaybackPolicy::default()).unwrap();
    engine.play(100, ts(0)).unwrap();

    assert!(!engine.observe_video_preroll(video_preroll(&engine, 1, 1), ts(5)).unwrap());
    let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(17));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());

    assert_eq!(
        engine.time_until_next_wake(ts(17)).unwrap(),
        Some(frame_duration)
    );
    assert_eq!(
        ts(17).saturating_add(frame_duration),
        MonotonicTimestamp::from_duration(Duration::from_nanos(50_366_667))
    );
}

#[test]
fn invalid_or_stale_video_preroll_cannot_mutate_session() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let first_demand = engine.frame_demand().expect("first demand").identity();
    engine.stop(ts(1)).unwrap();
    engine.play(100, ts(1)).unwrap();
    let before = engine.snapshot();
    let high_water_before = engine.monotonic_high_water();

    assert!(!engine
        .observe_video_preroll(
            VideoPrerollObservation {
                demand: first_demand,
                ready_media_frames: 1,
                preservable_media_frames: 1,
                bounded_cold_activation_ready: true,
                presentation_successor: VideoPrerollSuccessor::Ready,
            },
            ts(2)
        )
        .unwrap());
    assert_eq!(engine.snapshot(), before);
    assert_eq!(engine.monotonic_high_water(), high_water_before);

    let mut wrong_demand = engine.frame_demand().expect("current demand").identity();
    wrong_demand.target_frame += 1;
    assert!(!engine
        .observe_video_preroll(
            VideoPrerollObservation {
                demand: wrong_demand,
                ready_media_frames: 1,
                preservable_media_frames: 1,
                bounded_cold_activation_ready: true,
                presentation_successor: VideoPrerollSuccessor::Ready,
            },
            ts(2)
        )
        .unwrap());
    assert_eq!(engine.snapshot(), before);
    assert_eq!(engine.monotonic_high_water(), high_water_before);

    assert_eq!(
        engine.observe_video_preroll(video_preroll(&engine, 2, 1), ts(2)),
        Err(PlaybackError::InvalidVideoPrerollObservation)
    );
    assert_eq!(
        engine.observe_video_preroll(
            video_preroll(
                &engine,
                MAX_BOUNDED_VIDEO_PREROLL_FRAMES,
                MAX_BOUNDED_VIDEO_PREROLL_FRAMES + 1,
            ),
            ts(3)
        ),
        Err(PlaybackError::InvalidVideoPrerollObservation)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn audio_loss_handoff_is_continuous_and_never_uses_video_as_master() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .unwrap();
    let before = engine.tick(ts(400)).unwrap();
    let handoff = engine.audio_device_lost(ts(400)).unwrap();
    let after = engine.tick(ts(440)).unwrap();

    assert_eq!(before.position, handoff.position);
    assert_eq!(handoff.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(after.position.frame, before.position.frame + 1);
}

#[test]
fn seek_invalidates_old_epoch_delivery() {
    let mut engine = engine();
    let first = engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let current = engine.seek(FramePosition::new(50, Rational::new(1, 25)), ts(10)).unwrap();

    let accepted = engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(
                FrameDemandIdentity {
                    epoch: first.epoch,
                    quality_revision: first.quality_revision,
                    sequence: FrameDemandSequence(0),
                    target_frame: 0,
                },
                FrameDeliveryKind::Ready,
            )
            .complete_at(ts(0)),
        )
        .unwrap();
    assert!(!accepted.accepted());
    assert_eq!(engine.snapshot(), current);
}

#[test]
fn independent_transports_cannot_complete_each_others_frame_demands() {
    let mut program = engine();
    let mut source = engine();
    let binding = timeline_binding(100);
    let position = FramePosition::new(10, Rational::new(1, 25));
    program.seek_timeline(binding, position, ts(0)).unwrap();
    source.seek_timeline(binding, position, ts(0)).unwrap();
    let program_demand = program.pending_frame_demand().unwrap();
    let source_demand = source.pending_frame_demand().unwrap();

    assert_eq!(program_demand.epoch.get(), source_demand.epoch.get());
    assert_ne!(program_demand.identity(), source_demand.identity());
    assert_eq!(program.clone().pending_frame_demand(), Some(program_demand));

    let ticket =
        FramePresentationTicket::for_demand(program_demand, FramePresentationQuality::Ready);
    assert_eq!(
        source.frame_presentation_delivery_kind(ticket, ts(0)).unwrap(),
        None
    );
    let foreign =
        FrameDeliveryCandidate::for_demand(program_demand.identity(), FrameDeliveryKind::Ready)
            .complete_at(ts(0));
    assert!(!source.observe_frame_delivery(foreign).unwrap().accepted());
    assert_eq!(source.pending_frame_demand(), Some(source_demand));

    let local =
        FrameDeliveryCandidate::for_demand(source_demand.identity(), FrameDeliveryKind::Ready)
            .complete_at(ts(0));
    assert!(source.observe_frame_delivery(local).unwrap().accepted());
    assert_eq!(program.pending_frame_demand(), Some(program_demand));
}

#[test]
fn atomic_running_seek_rotates_one_epoch_and_publishes_priming_demand() {
    let mut engine = engine();
    engine
        .play_timeline(
            timeline_binding(100),
            FramePosition::new(0, Rational::new(1, 25)),
            ts(0),
        )
        .unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let prior_epoch = engine.snapshot().epoch;

    let snapshot = engine
        .seek_timeline(
            timeline_binding(100),
            FramePosition::new(50, Rational::new(1, 25)),
            ts(10),
        )
        .unwrap();
    let demand = engine.pending_frame_demand().expect("running seek demand");

    assert_eq!(snapshot.epoch.get(), prior_epoch.get() + 1);
    assert_eq!(snapshot.state, TransportState::Priming);
    assert_eq!(snapshot.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(demand.target, snapshot.position);
    assert!(demand.deadline.is_some());
}

#[test]
fn seek_audio_preparation_keeps_video_demand_and_starts_clock_at_admission() {
    for video_ready in [false, true] {
        let mut engine = engine();
        engine.play(100, ts(0)).unwrap();
        engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
        let old = engine.snapshot().epoch;
        let target = FramePosition::new(30, Rational::new(1, 25));
        let seek = engine
            .seek_timeline_awaiting_audio_source(timeline_binding(100), target, ts(10))
            .unwrap();
        let demand = engine.pending_frame_demand().unwrap();
        let after_deadline =
            demand.deadline.unwrap().checked_add(engine.frame_period().unwrap()).unwrap();
        if video_ready {
            let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, ts(11));
            assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
            engine.observe_video_preroll(video_preroll(&engine, 0, 0), ts(12)).unwrap();
        }
        assert!(!engine.audio_source_prepared(old, ts(13)).unwrap());
        assert_eq!(
            engine.complete_priming(ClockMaster::Synthetic, ts(13)).unwrap().state,
            TransportState::Priming
        );
        let waiting = engine.tick(after_deadline).unwrap();
        assert_eq!(
            (waiting.state, waiting.position),
            (TransportState::Priming, target)
        );
        assert_eq!(engine.frame_demand().unwrap().identity(), demand.identity());
        assert_eq!(engine.next_wake(after_deadline).unwrap(), None);
        assert!(engine.audio_source_prepared(seek.epoch, after_deadline).unwrap());
        assert!(!engine.audio_source_prepared(seek.epoch, after_deadline).unwrap());
        let started = engine.tick(after_deadline).unwrap();
        assert_eq!(
            (started.state, started.position),
            (TransportState::Playing, target)
        );
        let next = after_deadline.checked_add(engine.frame_period().unwrap()).unwrap();
        assert_eq!(engine.tick(next).unwrap().position.frame, target.frame + 1);
    }
}

#[test]
fn stop_pause_and_later_seek_reject_retired_audio_preparation() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    let seek = |engine: &mut PlaybackEngine, frame, now| {
        engine
            .seek_timeline_awaiting_audio_source(
                timeline_binding(100),
                FramePosition::new(frame, Rational::new(1, 25)),
                now,
            )
            .unwrap()
    };
    let previous = seek(&mut engine, 15, ts(10));
    let current = seek(&mut engine, 31, ts(20));
    assert!(!engine.audio_source_prepared(previous.epoch, ts(30)).unwrap());
    engine.pause(ts(40)).unwrap();
    assert!(!engine.audio_source_prepared(current.epoch, ts(50)).unwrap());
    assert_eq!(engine.snapshot().position, current.position);
    assert_eq!(engine.snapshot().state, TransportState::Paused);
    engine.play(100, ts(60)).unwrap();
    let last = seek(&mut engine, 50, ts(70));
    engine.stop(ts(80)).unwrap();
    assert!(!engine.audio_source_prepared(last.epoch, ts(90)).unwrap());
    assert_eq!(engine.snapshot().position.frame, 0);
    assert_eq!(engine.snapshot().state, TransportState::Stopped);
}

#[test]
fn rejected_atomic_binding_does_not_consume_time_or_mutate_transport() {
    let mut engine = engine();
    let before = engine.snapshot();

    let rejected = engine.play_timeline(
        timeline_binding(100),
        FramePosition::new(0, Rational::new(1, 30)),
        ts(10),
    );

    assert_eq!(rejected, Err(PlaybackError::MismatchedTimelineTimeBase));
    assert_eq!(engine.snapshot(), before);
    engine
        .play_timeline(
            timeline_binding(100),
            FramePosition::new(0, Rational::new(1, 25)),
            ts(5),
        )
        .expect("rejected binding must not consume monotonic time");
}

#[test]
fn paused_seek_publishes_an_untimed_current_frame_demand() {
    let mut engine = engine();

    let snapshot = engine.seek(FramePosition::new(50, Rational::new(1, 25)), ts(10)).expect("seek");
    let demand = engine.pending_frame_demand().expect("paused seek demand");

    assert_eq!(snapshot.state, TransportState::Paused);
    assert_eq!(demand.target, snapshot.position);
    assert!(demand.deadline.is_none());
    let ticket = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready);
    assert_eq!(ticket.deadline(), None);
    assert_eq!(
        ticket.complete_at(ts(10_000)).kind(),
        FrameDeliveryKind::Ready
    );
}

#[test]
fn sustained_pressure_recovers_by_resolution_without_proxy_semantics() {
    let policy = PlaybackPolicy {
        priming_limit: Duration::from_millis(500),
        pressure_window: 4,
        pressure_threshold: 3,
        healthy_deliveries_to_recover: 2,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();
    let playing = engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    for (index, kind) in [
        FrameDeliveryKind::Late,
        FrameDeliveryKind::Late,
        FrameDeliveryKind::Ready,
        FrameDeliveryKind::Failed,
    ]
    .into_iter()
    .enumerate()
    {
        engine.tick(ts((index as u64 + 1) * 40)).unwrap();
        let completed_at = ts((index as u64 + 1) * 40);
        let delivery = current_delivery(&engine, kind, completed_at);
        engine.observe_frame_delivery(delivery).unwrap();
    }
    let recovering = engine.snapshot();
    assert_eq!(recovering.state, TransportState::Recovering);
    assert_eq!(recovering.preview_scale, PreviewResolutionScale::Half);
    assert!(recovering.quality_revision > playing.quality_revision);

    for index in 0..2 {
        engine.tick(ts(200 + index * 40)).unwrap();
        let completed_at = ts(200 + index * 40);
        let delivery = current_delivery(&engine, FrameDeliveryKind::Ready, completed_at);
        engine.observe_frame_delivery(delivery).unwrap();
    }
    assert_eq!(engine.snapshot().state, TransportState::Playing);
    assert_eq!(
        engine.snapshot().preview_scale,
        PreviewResolutionScale::Full
    );
}

#[test]
fn recovery_counts_only_deliveries_at_the_current_scale() {
    use FrameDeliveryKind::{Degraded, Late, Ready};
    use PreviewResolutionScale::{Full, Half};

    let policy = PlaybackPolicy {
        pressure_window: 3,
        pressure_threshold: 2,
        healthy_deliveries_to_recover: 2,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 50), policy).unwrap();
    let mut now = ts(0);
    engine.play(100, now).unwrap();
    let first = current_delivery(&engine, Degraded, now);
    engine.observe_frame_delivery(first).unwrap();
    engine.observe_video_preroll(video_preroll(&engine, 1, 1), now).unwrap();

    let mut deliver = |kind| {
        now = now.checked_add(engine.frame_period().unwrap()).unwrap();
        engine.tick(now).unwrap();
        let delivery = current_delivery(&engine, kind, now);
        engine.observe_frame_delivery(delivery).unwrap();
        engine.snapshot().preview_scale
    };
    assert_eq!(deliver(Degraded), Full);
    // The last Full result is healthy, but closes a pressured window.
    assert_eq!(deliver(Ready), Half);
    assert_eq!(deliver(Ready), Half, "only one healthy Half delivery");
    assert_eq!(deliver(Ready), Full);
    // Half results cannot fill the next Full pressure window either.
    assert_eq!(deliver(Late), Full);
    assert_eq!(deliver(Late), Full, "only two observations at Full");
    assert_eq!(deliver(Late), Half);
}

#[test]
fn repeated_presentable_degradation_enters_resolution_recovery() {
    let policy = PlaybackPolicy {
        pressure_window: 3,
        pressure_threshold: 3,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();

    let priming_delivery = current_delivery(&engine, FrameDeliveryKind::Degraded, ts(0));
    engine.observe_frame_delivery(priming_delivery).unwrap();
    engine.observe_video_preroll(video_preroll(&engine, 1, 1), ts(0)).unwrap();
    assert_eq!(engine.snapshot().state, TransportState::Playing);

    for index in 1..=2 {
        engine.tick(ts(index * 40)).unwrap();
        let completed_at = ts(index * 40);
        let delivery = current_delivery(&engine, FrameDeliveryKind::Degraded, completed_at);
        engine.observe_frame_delivery(delivery).unwrap();
    }

    assert_eq!(engine.snapshot().state, TransportState::Recovering);
    assert_eq!(
        engine.snapshot().preview_scale,
        PreviewResolutionScale::Half
    );
}

#[test]
fn clock_superseded_unpresented_demands_escalate_bounded_resolution_recovery() {
    let policy = PlaybackPolicy {
        pressure_window: 3,
        pressure_threshold: 3,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    engine.tick(ts(40)).unwrap();
    engine.tick(ts(80)).unwrap();
    engine.tick(ts(120)).unwrap();

    assert_eq!(engine.snapshot().state, TransportState::Recovering);
    assert_eq!(
        engine.snapshot().preview_scale,
        PreviewResolutionScale::Half
    );
    assert_eq!(
        engine.pending_frame_demand().expect("recovery demand").target.frame,
        3
    );

    for instant in [160, 200] {
        engine.tick(ts(instant)).unwrap();
    }
    assert_eq!(
        engine.snapshot().preview_scale,
        PreviewResolutionScale::Half,
        "less than one complete pressure window must not thrash scale"
    );
    engine.tick(ts(240)).unwrap();
    assert_eq!(
        engine.snapshot().preview_scale,
        PreviewResolutionScale::Quarter,
        "a complete window with no current Half result must authorize the next bounded reduction"
    );
}

#[test]
fn blocked_delivery_is_not_reclassified_as_buffering_or_pressure() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let delivery = current_delivery(&engine, FrameDeliveryKind::Blocked, ts(0));
    engine.observe_frame_delivery(delivery).unwrap();
    assert_eq!(engine.snapshot().state, TransportState::Blocked);
    assert_eq!(engine.snapshot().clock_master, None);
}

#[test]
fn non_monotonic_time_is_rejected_without_moving_position() {
    let mut engine = engine();
    engine.play(100, ts(100)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(100)).unwrap();
    let before = engine.snapshot();
    assert_eq!(
        engine.tick(ts(99)),
        Err(PlaybackError::NonMonotonicTimestamp)
    );
    assert_eq!(engine.snapshot(), before);
}

#[test]
fn fractional_rates_do_not_accumulate_float_drift() {
    let mut engine =
        PlaybackEngine::new(Rational::new(1001, 30000), PlaybackPolicy::default()).unwrap();
    engine.play(100_000, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let snapshot = engine
        .tick(MonotonicTimestamp::from_duration(Duration::from_secs(1001)))
        .unwrap();
    assert_eq!(snapshot.position.frame, 30_000);
}

#[test]
fn editorial_shuttle_changes_direction_and_rate_without_losing_exact_phase() {
    let mut engine = engine();
    engine
        .seek_timeline(
            timeline_binding(100),
            FramePosition::new(50, Rational::new(1, 25)),
            ts(0),
        )
        .expect("position");
    let reverse = engine
        .shuttle_timeline(
            timeline_binding(100),
            FramePosition::new(50, Rational::new(1, 25)),
            PlaybackShuttleDirection::Reverse,
            ts(0),
        )
        .expect("reverse");
    assert_eq!(reverse.rate, PlaybackRate::REVERSE_1X);
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("reverse priming");
    assert_eq!(
        engine.tick(ts(40)).expect("reverse tick").position.frame,
        49
    );

    let faster = engine
        .shuttle_timeline(
            timeline_binding(100),
            engine.snapshot().position,
            PlaybackShuttleDirection::Reverse,
            ts(40),
        )
        .expect("faster reverse");
    assert_eq!(faster.rate, PlaybackRate::new(-2, 1).expect("rate"));
    engine.complete_priming(ClockMaster::Synthetic, ts(40)).expect("faster priming");
    assert_eq!(engine.tick(ts(60)).expect("faster tick").position.frame, 48);

    let forward = engine
        .shuttle_timeline(
            timeline_binding(100),
            engine.snapshot().position,
            PlaybackShuttleDirection::Forward,
            ts(60),
        )
        .expect("direction change");
    assert_eq!(forward.rate, PlaybackRate::FORWARD_1X);
    engine
        .complete_priming(ClockMaster::Synthetic, ts(60))
        .expect("forward priming");
    assert_eq!(
        engine.tick(ts(100)).expect("forward tick").position.frame,
        49
    );
}

#[test]
fn fractional_phase_rounding_is_direction_symmetric() {
    let origin = MonotonicTimestamp::from_duration(Duration::ZERO);
    let observed = MonotonicTimestamp::from_duration(Duration::from_nanos(3));
    let anchor_phase = 1_000_i128;

    let mut forward = engine();
    forward.rate = PlaybackRate::new(1, 2).expect("forward half rate");
    forward.reanchor_at_phase(origin, anchor_phase);

    let mut reverse = engine();
    reverse.rate = PlaybackRate::new(-1, 2).expect("reverse half rate");
    reverse.reanchor_at_phase(origin, anchor_phase);

    assert_eq!(
        forward.synthetic_phase_ns_at(observed).expect("forward phase"),
        1_001
    );
    assert_eq!(
        reverse.synthetic_phase_ns_at(observed).expect("reverse phase"),
        999
    );
}

#[test]
fn reverse_shuttle_reaches_start_with_an_untimed_boundary_frame() {
    let mut engine = engine();
    engine
        .seek_timeline(
            timeline_binding(100),
            FramePosition::new(1, Rational::new(1, 25)),
            ts(0),
        )
        .expect("position");
    engine
        .shuttle_timeline(
            timeline_binding(100),
            FramePosition::new(1, Rational::new(1, 25)),
            PlaybackShuttleDirection::Reverse,
            ts(0),
        )
        .expect("reverse");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");

    assert_eq!(
        engine.projected_synthetic_frame_at(ts(40)).unwrap(),
        Some(0)
    );
    let ended = engine.tick(ts(40)).expect("boundary");
    let still = engine.frame_demand().expect("boundary still");
    assert_eq!(ended.state, TransportState::Ended);
    assert_eq!(ended.position.frame, 0);
    assert_eq!(still.kind, FrameDemandKind::PersistentStill);
    assert_eq!(still.target.frame, 0);
}

#[test]
fn varispeed_deadlines_scale_in_runtime_and_never_admit_audio_master() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("priming");
    engine
        .shuttle_timeline(
            timeline_binding(100),
            engine.snapshot().position,
            PlaybackShuttleDirection::Forward,
            ts(0),
        )
        .expect("2x");
    assert_eq!(
        engine.snapshot().rate,
        PlaybackRate::new(2, 1).expect("rate")
    );
    assert_eq!(
        engine.complete_priming(ClockMaster::AudioDevice, ts(0)),
        Err(PlaybackError::AudioClockIncompatiblePlaybackRate)
    );
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("synthetic");
    assert_eq!(
        engine.pending_frame_demand().and_then(|demand| demand.deadline),
        Some(ts(10))
    );

    let observation = audio_observation(&engine, 1_000, ts(1));
    let snapshot = engine.observe_audio_device_clock(observation).expect("muted audio evidence");
    assert_eq!(snapshot.clock_master, Some(ClockMaster::Synthetic));
}

#[test]
fn timeline_binding_rejects_a_negative_content_extent() {
    assert_eq!(
        PlaybackTimelineBinding::new(None, 1, Rational::new(1, 25), -1),
        Err(PlaybackError::InvalidTimelineExtent)
    );
}

#[test]
fn transport_arithmetic_failure_does_not_publish_a_partial_session() {
    let mut engine = engine();
    let before_snapshot = engine.snapshot();
    let before_demand = engine.frame_demand();
    let before_sequence_id = engine.sequence_id();
    let before_timeline_revision = engine.timeline_revision();
    let before_timestamp = engine.last_timestamp;
    let before_demand_sequence = engine.next_demand_sequence;
    let overflowing_time_base = Rational::new(i64::MAX, 1);
    let binding =
        PlaybackTimelineBinding::new(Some(SequenceId::new()), 99, overflowing_time_base, i64::MAX)
            .expect("positive binding");

    let result = engine.play_timeline(
        binding,
        FramePosition::new(i64::MAX, overflowing_time_base),
        ts(0),
    );

    assert_eq!(result, Err(PlaybackError::TransportArithmeticOverflow));
    assert_eq!(engine.snapshot(), before_snapshot);
    assert_eq!(engine.frame_demand(), before_demand);
    assert_eq!(engine.sequence_id(), before_sequence_id);
    assert_eq!(engine.timeline_revision(), before_timeline_revision);
    assert_eq!(engine.last_timestamp, before_timestamp);
    assert_eq!(engine.next_demand_sequence, before_demand_sequence);
}

#[test]
fn invalid_audio_clock_position_does_not_publish_observation_or_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let before_snapshot = engine.snapshot();
    let before_demand = engine.frame_demand();
    let mut invalid = audio_observation(&engine, 100, ts(10));
    invalid.estimated_latency_frames = 101;

    let result = engine.observe_audio_device_clock(invalid);

    assert_eq!(result, Err(PlaybackError::InvalidAudioClockPosition));
    assert_eq!(engine.snapshot(), before_snapshot);
    assert_eq!(engine.frame_demand(), before_demand);
}

#[test]
fn fractional_frame_demand_uses_phase_budget_before_exact_frame_boundary() {
    let mut engine =
        PlaybackEngine::new(Rational::new(1001, 30000), PlaybackPolicy::default()).unwrap();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    let demand = engine.pending_frame_demand().expect("fractional demand");
    assert_eq!(
        demand.deadline,
        Some(MonotonicTimestamp::from_duration(Duration::from_millis(20)))
    );
    let boundary = engine
        .tick(MonotonicTimestamp::from_duration(Duration::from_nanos(
            33_366_667,
        )))
        .expect("exact boundary");
    assert_eq!(boundary.position.frame, 1);
}

#[test]
fn next_wake_delay_uses_remaining_presentation_phase_budget() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    assert_eq!(
        engine.time_until_next_wake(ts(10)).unwrap(),
        Some(Duration::from_millis(10))
    );
}

#[test]
fn audio_clock_wake_does_not_sleep_past_the_projected_video_boundary() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("audio handoff");
    let demand = engine.pending_frame_demand().expect("initial audio demand");
    let delivery = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready)
        .complete_at(ts(1));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());

    assert_eq!(
        engine.next_wake(ts(20)).unwrap(),
        Some(PlaybackWake {
            after: Duration::from_millis(2),
            reason: PlaybackWakeReason::AudioDevicePoll,
        })
    );
    assert_eq!(
        engine.next_wake(ts(39)).unwrap(),
        Some(PlaybackWake {
            after: Duration::from_millis(1),
            reason: PlaybackWakeReason::FrameBoundary,
        })
    );
}

#[test]
fn expired_presentation_wake_is_consumed_without_renewing_the_demand_deadline() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let demand = engine.pending_frame_demand().expect("pending picture");
    let deadline = demand.deadline.expect("timed picture");
    assert_eq!(deadline, ts(20));
    assert_eq!(
        engine.next_wake(deadline).unwrap().unwrap().after(),
        Duration::ZERO
    );

    engine.tick(deadline).unwrap();
    for _ in 0..100 {
        assert_eq!(engine.pending_frame_demand(), Some(demand));
        assert!(engine.next_wake(deadline).unwrap().unwrap().after() > Duration::ZERO);
        engine.tick(deadline).unwrap();
    }
    let ticket = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready);
    let delivery = ticket.complete_at(ts(21));
    assert_eq!(delivery.kind(), FrameDeliveryKind::Degraded);
    let beyond_grace = deadline
        .checked_add(Duration::from_nanos(demand.late_presentation_grace_ns + 1))
        .unwrap();
    assert_eq!(
        ticket.complete_at(beyond_grace).kind(),
        FrameDeliveryKind::Late
    );
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());

    engine.tick(ts(40)).unwrap();
    let successor = engine.pending_frame_demand().expect("next picture");
    assert_ne!(successor.identity(), demand.identity());
    let successor_deadline = successor.deadline.unwrap();
    assert_eq!(
        engine.next_wake(successor_deadline).unwrap().unwrap().after(),
        Duration::ZERO
    );
    engine.tick(successor_deadline).unwrap();
    assert!(engine.next_wake(successor_deadline).unwrap().unwrap().after() > Duration::ZERO);
}

#[test]
fn invalid_recovery_policy_is_rejected_at_the_interface() {
    let result = PlaybackEngine::new(
        Rational::new(1, 25),
        PlaybackPolicy {
            priming_limit: Duration::from_millis(500),
            pressure_window: 4,
            pressure_threshold: 5,
            healthy_deliveries_to_recover: 1,
            ..PlaybackPolicy::default()
        },
    );
    assert!(matches!(result, Err(PlaybackError::InvalidPolicy)));
}

#[test]
fn paused_playhead_may_seek_beyond_current_content_end() {
    let mut engine = engine();
    engine
        .seek_timeline(
            timeline_binding(20),
            FramePosition::new(120, Rational::new(1, 25)),
            ts(0),
        )
        .unwrap();
    let snapshot = engine.seek(FramePosition::new(200, Rational::new(1, 25)), ts(0)).unwrap();
    assert_eq!(snapshot.state, TransportState::Paused);
    assert_eq!(snapshot.position.frame, 200);
}

#[test]
fn duplicate_terminal_delivery_cannot_mutate_pressure_twice() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let delivery = current_delivery(&engine, FrameDeliveryKind::Late, ts(0));
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    assert!(!engine.observe_frame_delivery(delivery).unwrap().accepted());
}

#[test]
fn frame_demand_identity_and_deadline_advance_once_per_target() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let first = engine.frame_demand().expect("initial demand");
    assert_eq!(first.target.frame, 0);
    assert_eq!(first.deadline, Some(ts(20)));

    engine.tick(ts(10)).unwrap();
    assert_eq!(engine.frame_demand(), Some(first));

    engine.tick(ts(40)).unwrap();
    let second = engine.frame_demand().expect("next demand");
    assert_eq!(second.target.frame, 1);
    assert!(second.sequence.get() > first.sequence.get());
    assert_eq!(second.deadline, Some(ts(60)));
}

#[test]
fn running_demand_deadline_uses_remaining_synthetic_clock_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();

    let mid_frame = engine.tick(ts(55)).expect("mid-frame tick");
    let mid_frame_demand = engine.pending_frame_demand().expect("mid-frame demand");
    assert_eq!(mid_frame.position.frame, 1);
    assert_eq!(mid_frame_demand.target.frame, 1);
    assert_eq!(mid_frame_demand.deadline, Some(ts(60)));

    let tardy = engine.tick(ts(159)).expect("tardy tick");
    let tardy_demand = engine.pending_frame_demand().expect("tardy demand");
    assert_eq!(tardy.position.frame, 3);
    assert_eq!(tardy_demand.target.frame, 3);
    assert_eq!(tardy_demand.deadline, Some(ts(159)));
}

#[test]
fn audio_phase_budget_overrides_generic_late_grace_at_commit() {
    let mut engine = engine();
    engine.play(100, ts(0)).expect("play");
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("aligned audio handoff");
    let demand = engine.pending_frame_demand().expect("audio demand");
    let ticket = FramePresentationTicket::for_demand(demand, FramePresentationQuality::Ready);

    assert_eq!(ticket.delivery_kind_at(ts(9)), FrameDeliveryKind::Degraded);
    assert_eq!(
        engine
            .frame_presentation_delivery_kind(ticket, ts(9))
            .expect("phase classification"),
        Some(FrameDeliveryKind::Late),
        "generic late grace cannot authorize a frame beyond the A/V phase budget"
    );
    assert!(matches!(
        engine
            .frame_presentation_delivery_kind(ticket, ts(5))
            .expect("on-time phase classification"),
        Some(FrameDeliveryKind::Ready | FrameDeliveryKind::Degraded)
    ));

    let mut stale = ticket;
    stale.identity.sequence = FrameDemandSequence(stale.identity.sequence.get() + 1);
    assert_eq!(
        engine
            .frame_presentation_delivery_kind(stale, ts(5))
            .expect("stale authority classification"),
        None
    );
}
#[test]
fn audio_clock_demand_deadline_uses_observed_media_phase() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine
        .observe_audio_device_clock(audio_observation(&engine, 1_000, ts(0)))
        .expect("audio handoff");

    let snapshot = engine
        .observe_audio_device_clock(audio_observation(&engine, 3_640, ts(55)))
        .expect("mid-frame audio observation");
    let demand = engine.pending_frame_demand().expect("audio-clock demand");

    assert_eq!(snapshot.clock_master, Some(ClockMaster::AudioDevice));
    assert_eq!(snapshot.position.frame, 1);
    assert_eq!(demand.target.frame, 1);
    assert_eq!(demand.deadline, Some(ts(55)));
}

#[test]
fn audio_clock_handoff_accounts_for_point_and_growing_uncertainty() {
    let mut ahead = engine();
    ahead.play(100, ts(0)).unwrap();
    ahead.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    ahead.tick(ts(20)).unwrap();
    let synthetic = ahead.pending_frame_demand().expect("synthetic demand");
    let handed_off = ahead
        .observe_audio_device_clock(audio_observation(&ahead, 2_440, ts(20)))
        .expect("ahead audio handoff");
    let audio = ahead.pending_frame_demand().expect("audio demand");
    assert_eq!(handed_off.clock_master, Some(ClockMaster::AudioDevice));
    assert_ne!(audio.sequence, synthetic.sequence);
    assert_eq!(audio.deadline, synthetic.deadline);
    assert_eq!(audio.deadline, Some(ts(20)));

    let mut behind = engine();
    behind.play(100, ts(0)).unwrap();
    behind.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    behind.tick(ts(20)).unwrap();
    let synthetic = behind.pending_frame_demand().expect("synthetic demand");
    let handed_off = behind
        .observe_audio_device_clock(audio_observation(&behind, 1_480, ts(20)))
        .expect("behind audio handoff");
    let audio = behind.pending_frame_demand().expect("audio demand");
    assert_eq!(handed_off.clock_master, Some(ClockMaster::AudioDevice));
    assert_ne!(audio.sequence, synthetic.sequence);
    assert_eq!(audio.deadline, synthetic.deadline);

    let mut aligned = engine();
    aligned.play(100, ts(0)).unwrap();
    aligned.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    aligned
        .observe_audio_device_clock(audio_observation(&aligned, 1_000, ts(0)))
        .expect("aligned audio handoff");
    let audio = aligned.pending_frame_demand().expect("aligned audio demand");
    assert_eq!(
        audio.deadline,
        Some(MonotonicTimestamp::from_duration(Duration::from_nanos(
            7_500_000,
        )))
    );
}

#[test]
fn quality_revision_transitions_defer_new_demand_until_the_next_frame() {
    let policy = PlaybackPolicy {
        pressure_window: 1,
        pressure_threshold: 1,
        healthy_deliveries_to_recover: 1,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine.tick(ts(10)).unwrap();

    let full_quality = engine.pending_frame_demand().expect("full-quality demand");
    assert_eq!(full_quality.deadline, Some(ts(20)));
    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(full_quality.identity(), FrameDeliveryKind::Late,)
                .complete_at(ts(10))
        )
        .expect("pressure delivery")
        .accepted());

    assert_eq!(engine.snapshot().state, TransportState::Recovering);
    assert!(
        engine.pending_frame_demand().is_none(),
        "the terminally completed coordinate must not receive another demand against its spent deadline"
    );

    let subframe = engine.tick(ts(11)).unwrap();
    assert_eq!(subframe.position, full_quality.target);
    assert!(
        engine.pending_frame_demand().is_none(),
        "a subframe clock observation must not reissue the completed coordinate for its new quality revision"
    );

    engine.tick(ts(40)).unwrap();
    let recovery = engine.pending_frame_demand().expect("next-frame recovery demand");
    assert_eq!(recovery.target.frame, full_quality.target.frame + 1);
    assert_eq!(recovery.deadline, Some(ts(60)));
    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(recovery.identity(), FrameDeliveryKind::Ready)
                .complete_at(ts(40))
        )
        .expect("healthy recovery delivery")
        .accepted());

    assert_eq!(engine.snapshot().state, TransportState::Playing);
    assert!(
        engine.pending_frame_demand().is_none(),
        "quality restoration also applies at the next clock boundary"
    );
    engine.tick(ts(80)).unwrap();
    let restored = engine.pending_frame_demand().expect("restored next-frame demand");
    assert_eq!(restored.target.frame, recovery.target.frame + 1);
    assert_eq!(restored.preview_scale, PreviewResolutionScale::Full);
    assert_eq!(restored.deadline, Some(ts(100)));
}

#[test]
fn bounded_recovery_can_reissue_the_current_quality_after_a_terminal_scale_change() {
    let policy = PlaybackPolicy {
        pressure_window: 1,
        pressure_threshold: 1,
        ..PlaybackPolicy::default()
    };
    let mut engine = PlaybackEngine::new(Rational::new(1, 25), policy).unwrap();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let original = engine.pending_frame_demand().expect("original demand");

    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(original.identity(), FrameDeliveryKind::Degraded,)
                .complete_at(ts(10)),
        )
        .expect("terminal degraded delivery")
        .accepted());
    let transitioned = engine.snapshot();
    assert_eq!(transitioned.state, TransportState::Recovering);
    assert!(transitioned.quality_revision > original.quality_revision);
    assert!(engine.pending_frame_demand().is_none());

    let recovery = engine
        .reissue_current_frame_demand_for_recovery(ts(11), ts(5_011))
        .expect("bounded current-quality recovery demand");
    assert_eq!(recovery.epoch, original.epoch);
    assert_eq!(recovery.target, original.target);
    assert_eq!(recovery.quality_revision, transitioned.quality_revision);
    assert_eq!(recovery.preview_scale, transitioned.preview_scale);
    assert_eq!(recovery.deadline, Some(ts(5_011)));
    assert_ne!(recovery.sequence, original.sequence);
}

#[test]
fn bounded_recovery_reissues_only_the_exact_current_running_demand() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let original = engine.pending_frame_demand().expect("original demand");
    let before = engine.snapshot();

    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(original.identity(), FrameDeliveryKind::Late)
                .complete_at(ts(21))
        )
        .unwrap()
        .accepted());
    assert!(engine.pending_frame_demand().is_none());

    let recovery = engine
        .reissue_current_frame_demand_for_recovery(ts(21), ts(5_021))
        .expect("bounded recovery demand");
    let after = engine.snapshot();
    assert_eq!(recovery.kind, FrameDemandKind::TimedPlayback);
    assert_eq!(recovery.epoch, original.epoch);
    assert_eq!(recovery.quality_revision, original.quality_revision);
    assert_eq!(recovery.target, original.target);
    assert_eq!(recovery.deadline, Some(ts(5_021)));
    assert_ne!(recovery.sequence, original.sequence);
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.position, before.position);
    assert_eq!(after.quality_revision, before.quality_revision);
    assert_eq!(after.state, before.state);
    assert_eq!(after.clock_master, before.clock_master);

    assert!(
        !engine
            .observe_frame_delivery(
                FrameDeliveryCandidate::for_demand(original.identity(), FrameDeliveryKind::Ready)
                    .complete_at(ts(22))
            )
            .unwrap()
            .accepted(),
        "the superseded recovery ticket must lose authority"
    );
    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(recovery.identity(), FrameDeliveryKind::Ready)
                .complete_at(ts(5_020))
        )
        .unwrap()
        .accepted());
}

#[test]
fn bounded_recovery_rejects_non_running_or_non_future_authority_atomically() {
    let mut stopped = engine();
    let before = stopped.snapshot();
    assert_eq!(
        stopped.reissue_current_frame_demand_for_recovery(ts(1), ts(10)),
        Err(PlaybackError::InvalidRecoveryFrameDemand)
    );
    assert_eq!(stopped.snapshot(), before);
    assert_eq!(stopped.monotonic_high_water(), ts(0));

    let mut running = engine();
    running.play(100, ts(0)).unwrap();
    running.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let demand = running.pending_frame_demand().expect("running demand");
    let before = running.snapshot();
    assert_eq!(
        running.reissue_current_frame_demand_for_recovery(ts(5), ts(5)),
        Err(PlaybackError::InvalidRecoveryFrameDemand)
    );
    assert_eq!(running.snapshot(), before);
    assert_eq!(running.pending_frame_demand(), Some(demand));
    assert_eq!(running.monotonic_high_water(), ts(0));
}

#[test]
fn natural_end_replaces_the_previous_terminal_with_an_untimed_final_demand() {
    let mut engine = engine();
    engine.play(2, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    engine.tick(ts(40)).unwrap();
    let penultimate = engine.pending_frame_demand().expect("penultimate demand");
    assert_eq!(penultimate.target.frame, 1);
    assert!(engine
        .observe_frame_delivery(
            FrameDeliveryCandidate::for_demand(penultimate.identity(), FrameDeliveryKind::Ready,)
                .complete_at(ts(40))
        )
        .unwrap()
        .accepted());

    let snapshot = engine.tick(ts(80)).unwrap();
    let final_demand = engine.pending_frame_demand().expect("final demand");

    assert_eq!(snapshot.state, TransportState::Ended);
    assert_eq!(final_demand.target.frame, 2);
    assert_eq!(final_demand.deadline, None);
    assert_eq!(
        final_demand.kind,
        FrameDemandKind::PersistentStill,
        "natural end retires the timed playback demand into a persistent still demand"
    );
    assert_eq!(
        engine.active_playback_demand(),
        None,
        "ended transport has no realtime playback demand"
    );
    assert!(final_demand.sequence.get() > penultimate.sequence.get());
}

#[test]
fn ended_still_demand_is_presentable_without_a_deadline_and_holds_until_superseded() {
    let mut engine = engine();
    engine.play(60, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    assert_eq!(
        engine.frame_demand().map(|demand| demand.kind),
        Some(FrameDemandKind::TimedPlayback)
    );
    assert!(engine.active_playback_demand().is_some());

    let snapshot = engine.tick(ts(2_400)).unwrap();
    assert_eq!(snapshot.state, TransportState::Ended);
    assert_eq!(snapshot.position.frame, 60);
    let still = engine.frame_demand().expect("ended still demand");
    assert_eq!(still.kind, FrameDemandKind::PersistentStill);
    assert_eq!(still.target.frame, 60);
    assert_eq!(still.deadline, None);

    // A late-by-any-amount presentation of the still frame is never Late:
    // the still obligation has no realtime deadline.
    let delivery = FramePresentationTicket::for_demand(still, FramePresentationQuality::Ready)
        .complete_at(ts(9_999));
    assert_eq!(delivery.kind(), FrameDeliveryKind::Ready);
    assert!(engine.observe_frame_delivery(delivery).unwrap().accepted());
    assert_eq!(engine.pending_frame_demand(), None);

    // Seek supersedes the consumed still demand with a fresh one.
    engine.seek(FramePosition::new(30, Rational::new(1, 25)), ts(10_000)).unwrap();
    let superseding = engine.frame_demand().expect("superseding demand");
    assert_eq!(superseding.kind, FrameDemandKind::PersistentStill);
    assert_eq!(superseding.target.frame, 30);
    assert_eq!(engine.active_playback_demand(), None);
    assert_ne!(superseding.identity(), still.identity());
}

#[test]
fn paused_and_stopped_transport_hold_persistent_still_demands() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.pause(ts(400)).unwrap();
    assert_eq!(
        engine.frame_demand().map(|demand| demand.kind),
        Some(FrameDemandKind::PersistentStill)
    );
    assert_eq!(engine.active_playback_demand(), None);

    engine.stop(ts(500)).unwrap();
    assert_eq!(
        engine.frame_demand().map(|demand| demand.kind),
        Some(FrameDemandKind::PersistentStill)
    );
    assert_eq!(engine.active_playback_demand(), None);
}

#[test]
fn delivery_for_superseded_demand_is_rejected_even_on_same_epoch() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();
    engine.complete_priming(ClockMaster::Synthetic, ts(0)).unwrap();
    let old = current_delivery(&engine, FrameDeliveryKind::Ready, ts(0));
    engine.tick(ts(40)).unwrap();

    assert!(!engine.observe_frame_delivery(old).unwrap().accepted());
    assert_eq!(engine.snapshot().state, TransportState::Playing);
}

#[test]
fn priming_timeout_starts_at_deadline_and_catches_up_without_extra_drift() {
    let mut engine = engine();
    engine.play(100, ts(0)).unwrap();

    let snapshot = engine.tick(ts(1750)).unwrap();

    assert_eq!(snapshot.state, TransportState::Playing);
    assert_eq!(snapshot.clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(snapshot.position.frame, 6);
}

fn native_hold_audio_engine() -> PlaybackEngine {
    let mut value = engine();
    value.play(1_000, ts(0)).expect("play");
    value.complete_priming(ClockMaster::Synthetic, ts(0)).expect("prime");
    value
        .observe_audio_device_clock(audio_observation(&value, 1_000, ts(0)))
        .expect("handoff");
    let mut observation = audio_observation(&value, 2_400, ts(40));
    observation.estimated_latency_frames = 480;
    value
        .observe_audio_device_clock(observation)
        .expect("qualified 1920-sample phase");
    assert_eq!(
        value.snapshot().clock_master,
        Some(ClockMaster::AudioDevice)
    );
    value
}

fn native_hold_sample(value: &PlaybackEngine, at: MonotonicTimestamp) -> i64 {
    value
        .authoritative_audio_sample_position_at(
            value.snapshot().epoch,
            at,
            AudioSampleRate::new(48_000).expect("sample rate"),
        )
        .expect("exact held sample")
        .sample()
}

#[test]
fn native_audio_control_hold_keeps_exact_phase_intent_and_pending_output_wake() {
    let mut value = native_hold_audio_engine();
    let epoch = value.snapshot().epoch;
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    assert_eq!(ticket.epoch(), epoch);
    assert_eq!(ticket.pending_generation(), 17);
    let target = value.frame_demand().expect("held picture").target;
    for now in [ts(1_000), ts(30_000), ts(120_000)] {
        let held = value.tick(now).expect("held clock");
        assert_eq!(held.state, TransportState::HoldingForNativeAudioControl);
        assert_eq!(held.clock_master, None);
        assert_eq!(held.epoch, epoch);
        assert_eq!(native_hold_sample(&value, now), 1_920);
        assert_eq!(
            value.frame_demand().expect("same held picture").target,
            target
        );
        let wake = value.next_wake(now).expect("quiescence wake").expect("bounded pending wake");
        assert_eq!(
            wake.reason(),
            PlaybackWakeReason::NativeAudioOutputQuiescence
        );
        assert_eq!(wake.after(), Duration::from_millis(2));
    }
}

#[test]
fn author_revision_preserves_native_hold_still_and_output_retirement() {
    for consumed in [false, true] {
        for finalized in [false, true] {
            let mut value = native_hold_audio_engine();
            let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
            if consumed {
                assert!(value
                    .observe_frame_delivery(current_delivery(
                        &value,
                        FrameDeliveryKind::Ready,
                        ts(45),
                    ))
                    .expect("consume held still")
                    .accepted());
            }
            if finalized {
                assert!(value
                    .finalize_native_audio_control_hold(ticket, None, ts(50))
                    .expect("controlled output-retirement proof"));
                if consumed {
                    // Finalization publishes a fresh still. Consume that demand
                    // too so revision is exercised against a consumed picture.
                    assert!(value
                        .observe_frame_delivery(current_delivery(
                            &value,
                            FrameDeliveryKind::Ready,
                            ts(55),
                        ))
                        .expect("consume finalized held still")
                        .accepted());
                }
            }
            let before = value.snapshot();
            let sample = native_hold_sample(&value, ts(60));
            let old = value.frame_demand().expect("held still before revision");
            assert_eq!(before.state, TransportState::HoldingForNativeAudioControl);
            assert_eq!(before.clock_master, None);
            assert_eq!(sample, 1_920);
            assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
            assert_eq!(old.kind, FrameDemandKind::PersistentStill);
            assert_eq!(old.deadline, None);
            assert_eq!(value.pending_frame_demand().is_none(), consumed);
            assert_eq!(
                value.native_audio_control_hold.expect("retained native hold").finalized,
                finalized
            );
            let binding = PlaybackTimelineBinding::new(
                value.sequence_id,
                2,
                before.position.time_base,
                value.end_frame,
            )
            .expect("same Sequence and grid, revised author content");
            assert_eq!(
                value.revise_timeline(binding, ts(60)).expect("revision"),
                before
            );
            assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
            assert_eq!(native_hold_sample(&value, ts(60)), sample);
            let revised = value.pending_frame_demand().expect("revised held still");
            assert_ne!(revised.identity(), old.identity());
            assert_eq!(revised.timeline_revision, 2);
            assert_eq!(revised.epoch, before.epoch);
            assert_eq!(revised.target, before.position);
            assert_eq!(revised.kind, FrameDemandKind::PersistentStill);
            assert_eq!(revised.deadline, None);
            assert!(!value
                .observe_frame_delivery(
                    FrameDeliveryCandidate::for_demand(old.identity(), FrameDeliveryKind::Ready)
                        .complete_at(ts(65)),
                )
                .expect("reject old still authority")
                .accepted());
            assert_eq!(value.pending_frame_demand(), Some(revised));
            assert_eq!(value.tick(ts(120_000)).expect("frozen native wait"), before);
            assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
            assert_eq!(native_hold_sample(&value, ts(120_000)), sample);
            let wake = value.next_wake(ts(120_000)).expect("output-retirement wake");
            if finalized {
                assert_eq!(wake, None);
            } else {
                let wake = wake.expect("pending callback retirement");
                assert_eq!(
                    wake.reason(),
                    PlaybackWakeReason::NativeAudioOutputQuiescence
                );
                assert_eq!(wake.after(), Duration::from_millis(2));
            }
        }
    }
}

#[test]
fn native_audio_control_hold_finalizes_only_matching_quiesced_device_evidence() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let mut final_observation = audio_observation(&value, 2_880, ts(50));
    final_observation.estimated_latency_frames = 480;
    let mut wrong_stream = final_observation;
    wrong_stream.stream_generation += 1;
    assert!(!value
        .finalize_native_audio_control_hold(ticket, Some(wrong_stream), ts(50))
        .expect("reject wrong stream"));
    assert_eq!(native_hold_sample(&value, ts(50)), 1_920);
    final_observation.observed_at = ts(60);
    assert!(value
        .finalize_native_audio_control_hold(ticket, Some(final_observation), ts(60))
        .expect("quiesced final"));
    assert_eq!(native_hold_sample(&value, ts(60)), 2_400);
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
    assert_eq!(value.snapshot().clock_master, None);
    assert_eq!(value.next_wake(ts(60)).expect("final wait"), None);
    assert!(!value
        .finalize_native_audio_control_hold(ticket, None, ts(70))
        .expect("final proof is one-shot"));
    value.tick(ts(120_000)).expect("cannot resume");
    assert_eq!(native_hold_sample(&value, ts(120_000)), 2_400);
}

#[test]
fn native_audio_control_hold_ignores_ordinary_device_observations() {
    let mut value = native_hold_audio_engine();
    value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    value
        .observe_audio_device_clock(audio_observation(&value, 48_000, ts(1_000)))
        .expect("ordinary callback cannot release");
    value
        .complete_priming(ClockMaster::Synthetic, ts(1_000))
        .expect("readiness is not candidate installation");
    value.tick(ts(120_000)).expect("remains held");
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
    assert_eq!(native_hold_sample(&value, ts(120_000)), 1_920);
}

#[test]
fn native_audio_control_hold_preserves_phase_floor_until_device_catches_up() {
    let mut value = native_hold_audio_engine();
    value.audio_device_anchor.as_mut().expect("device anchor").phase_floor_ns = Some(41_000_000);
    let mut observation = audio_observation(&value, 2_400, ts(40));
    observation.estimated_latency_frames = 480;
    let ticket = value
        .hold_for_native_audio_control(17, Some(observation), ts(40))
        .expect("hold keeps published floor");
    assert_eq!(native_hold_sample(&value, ts(40)), 1_968);
    let mut final_observation = audio_observation(&value, 2_496, ts(42));
    final_observation.estimated_latency_frames = 480;
    assert!(value
        .finalize_native_audio_control_hold(ticket, Some(final_observation), ts(42))
        .expect("device catches up"));
    assert_eq!(native_hold_sample(&value, ts(42)), 2_016);
}

#[test]
fn native_audio_control_hold_superseding_generation_retires_old_ticket_without_advancing() {
    let mut value = native_hold_audio_engine();
    let old = value.hold_for_native_audio_control(17, None, ts(40)).expect("first hold");
    let next = value
        .hold_for_native_audio_control(18, None, ts(50))
        .expect("new pending Media generation");
    assert_ne!(old, next);
    assert_eq!(old.epoch(), next.epoch());
    assert_eq!(native_hold_sample(&value, ts(50)), 1_920);
    assert!(!value
        .finalize_native_audio_control_hold(old, None, ts(60))
        .expect("stale pending generation"));
    assert!(value
        .finalize_native_audio_control_hold(next, None, ts(70))
        .expect("current no-device retirement"));
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
}

#[test]
fn native_audio_control_hold_user_seek_starts_new_epoch_and_rejects_old_final_anchor() {
    let mut value = native_hold_audio_engine();
    let old = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let seek = value
        .seek_timeline(
            timeline_binding(1_000),
            FramePosition::new(9, Rational::new(1, 25)),
            ts(50),
        )
        .expect("user seek retains play intent");
    assert_ne!(seek.epoch, old.epoch());
    assert_eq!(seek.state, TransportState::Priming);
    let current = value
        .hold_for_native_audio_control(18, None, ts(50))
        .expect("seek pending hold");
    assert!(!value
        .finalize_native_audio_control_hold(old, None, ts(60))
        .expect("stale epoch"));
    assert!(value
        .finalize_native_audio_control_hold(current, None, ts(70))
        .expect("new exact anchor"));
    assert_eq!(native_hold_sample(&value, ts(70)), 17_280);
}

#[test]
fn native_audio_control_hold_pause_and_stop_retire_wait_identity() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    assert_eq!(
        value.pause(ts(50)).expect("user pause").state,
        TransportState::Paused
    );
    assert_eq!(value.native_audio_control_hold_ticket(), None);
    assert!(!value
        .finalize_native_audio_control_hold(ticket, None, ts(60))
        .expect("paused ticket is stale"));
    value.stop(ts(70)).expect("stop");
    assert_eq!(value.snapshot().position.frame, 0);
    assert_eq!(value.snapshot().state, TransportState::Stopped);
}

#[test]
fn native_audio_control_hold_priming_never_expires_into_synthetic_clock() {
    let mut value = engine();
    value.play(1_000, ts(0)).expect("prime");
    let ticket = value.hold_for_native_audio_control(31, None, ts(0)).expect("pending startup");
    value.tick(ts(120_000)).expect("expired startup timer has no hold authority");
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
    assert_eq!(native_hold_sample(&value, ts(120_000)), 0);
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(120_000))
        .expect("no-device acknowledgement"));
    assert_eq!(value.next_wake(ts(120_000)).expect("no spin"), None);
}

#[test]
fn native_audio_control_hold_rejects_stale_or_unqualified_evidence_without_phase_change() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let mut observation = audio_observation(&value, 2_880, ts(50));
    observation.estimated_latency_frames = 480;
    let mut wrong_epoch = observation;
    wrong_epoch.epoch = PlaybackEpoch::fixture(999);
    let mut counter_regression = observation;
    counter_regression.consumed_frames = 2_399;
    let mut uncertainty = observation;
    uncertainty.uncertainty_frames = u32::MAX;
    let mut wrong_grid = observation;
    wrong_grid.media_anchor =
        AudioSamplePosition::new(0, AudioSampleRate::new(44_100).expect("different grid"));
    let mut stale_capture = observation;
    stale_capture.observed_at = ts(39);
    for rejected in [
        wrong_epoch,
        counter_regression,
        uncertainty,
        wrong_grid,
        stale_capture,
    ] {
        assert!(!value
            .finalize_native_audio_control_hold(ticket, Some(rejected), ts(50))
            .expect("unqualified final snapshot"));
        assert_eq!(native_hold_sample(&value, ts(50)), 1_920);
    }
    assert_eq!(
        value.hold_for_native_audio_control(16, None, ts(50)),
        Err(PlaybackError::InvalidNativeAudioControlHold)
    );
    assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(60))
        .expect("acknowledged retirement without usable clock proof"));
    assert_eq!(
        value.next_wake(ts(60)).expect("retirement polling complete"),
        None
    );
    assert_eq!(native_hold_sample(&value, ts(60)), 1_920);
}

#[test]
fn native_audio_control_hold_rejects_implausible_forward_callback_jump() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let mut observation = audio_observation(&value, 48_000_000, ts(50));
    observation.estimated_latency_frames = 480;
    assert!(!value
        .finalize_native_audio_control_hold(ticket, Some(observation), ts(50))
        .expect("elapsed/rate bound"));
    assert_eq!(native_hold_sample(&value, ts(50)), 1_920);
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(50))
        .expect("actual ack retains accepted phase"));
    assert!(value.next_wake(ts(50)).expect("final wait").is_none());
}

#[test]
fn native_configuration_paused_exit_keeps_final_subframe_sample_without_a_running_clock() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let mut observation = audio_observation(&value, 2_401, ts(50));
    observation.estimated_latency_frames = 480;
    assert!(value
        .finalize_native_audio_control_hold(ticket, Some(observation), ts(50))
        .expect("actual final phase"));
    assert_eq!(native_hold_sample(&value, ts(50)), 1_921);
    assert!(value
        .finish_native_audio_control_hold_paused(ticket, ts(60))
        .expect("matching configured owner"));
    assert_eq!(value.snapshot().state, TransportState::Paused);
    assert_eq!(value.snapshot().clock_master, None);
    assert_eq!(value.native_audio_control_hold_ticket(), None);
    assert_eq!(value.active_playback_demand(), None);
    for now in [ts(60), ts(1_000), ts(120_000)] {
        value.tick(now).expect("paused clock");
        assert_eq!(native_hold_sample(&value, now), 1_921);
        assert_eq!(value.snapshot().clock_master, None);
    }
    let time_base = value.snapshot().position.time_base;
    let binding = PlaybackTimelineBinding::new(
        value.sequence_id,
        value.timeline_revision,
        time_base,
        value.end_frame,
    )
    .expect("current paused binding");
    value
        .seek_timeline(binding, FramePosition::new(10, time_base), ts(120_001))
        .expect("later paused seek owns a fresh anchor");
    assert_eq!(native_hold_sample(&value, ts(120_001)), 19_200);
    assert_eq!(value.snapshot().clock_master, None);
}

#[test]
fn native_configuration_paused_exit_refuses_unfinalized_current_ticket() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    let before = value.snapshot();
    assert!(!value
        .finish_native_audio_control_hold_paused(ticket, ts(50))
        .expect("no callback finalization"));
    assert_eq!(value.snapshot(), before);
    assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
    assert_eq!(native_hold_sample(&value, ts(50)), 1_920);
}

#[test]
fn native_configuration_paused_exit_cannot_consume_a_superseding_ticket() {
    let mut value = native_hold_audio_engine();
    let old = value.hold_for_native_audio_control(17, None, ts(40)).expect("old hold");
    let current = value.hold_for_native_audio_control(18, None, ts(50)).expect("new exact hold");
    assert!(value
        .finalize_native_audio_control_hold(current, None, ts(60))
        .expect("current retirement"));
    assert!(!value
        .finish_native_audio_control_hold_paused(old, ts(70))
        .expect("old service result"));
    assert_eq!(value.native_audio_control_hold_ticket(), Some(current));
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
    assert!(value
        .finish_native_audio_control_hold_paused(current, ts(80))
        .expect("current configured result"));
    assert_eq!(value.snapshot().state, TransportState::Paused);
}

#[test]
fn native_configuration_paused_exit_is_once_only_and_explicit_play_is_fresh_priming() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(17, None, ts(40)).expect("hold");
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(50))
        .expect("output retired"));
    let old_epoch = value.snapshot().epoch;
    assert!(value
        .finish_native_audio_control_hold_paused(ticket, ts(60))
        .expect("applied paused"));
    assert!(!value
        .finish_native_audio_control_hold_paused(ticket, ts(70))
        .expect("duplicate service completion"));
    value.play(1_000, ts(80)).expect("explicit user play");
    assert_ne!(value.snapshot().epoch, old_epoch);
    assert_eq!(value.snapshot().state, TransportState::Priming);
    assert_eq!(value.snapshot().clock_master, Some(ClockMaster::Synthetic));
    assert_eq!(value.native_audio_control_hold_ticket(), None);
}

#[test]
fn native_scope_reprime_only_current_finalized_transport_intent() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(31, None, ts(40)).expect("hold");
    let old_epoch = value.snapshot().epoch;
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(50))
        .expect("actual output quiesced"));
    let binding = PlaybackTimelineBinding::new(
        value.sequence_id,
        value.timeline_revision + 1,
        value.position.time_base,
        value.end_frame,
    )
    .expect("accepted canonical revision");
    assert!(value
        .finish_native_audio_control_hold_reprime(ticket, binding, ts(60))
        .expect("current intent"));
    assert_eq!(value.snapshot().state, TransportState::Priming);
    assert_eq!(value.snapshot().clock_master, Some(ClockMaster::Synthetic));
    assert_ne!(value.snapshot().epoch, old_epoch);
    assert_eq!(
        native_hold_sample(&value, ts(60)),
        1920,
        "exact finalized subframe phase"
    );
    assert!(!value
        .finish_native_audio_control_hold_reprime(ticket, binding, ts(60))
        .expect("one-shot old ticket"));
}

#[test]
fn native_scope_reprime_refuses_unfinalized_output_and_wrong_sequence_without_mutation() {
    let mut value = native_hold_audio_engine();
    let ticket = value.hold_for_native_audio_control(31, None, ts(40)).expect("hold");
    let binding = PlaybackTimelineBinding::new(
        value.sequence_id,
        value.timeline_revision + 1,
        value.position.time_base,
        value.end_frame,
    )
    .expect("revision");
    assert!(!value
        .finish_native_audio_control_hold_reprime(ticket, binding, ts(50))
        .expect("output still live"));
    assert_eq!(
        value.snapshot().state,
        TransportState::HoldingForNativeAudioControl
    );
    assert!(value
        .finalize_native_audio_control_hold(ticket, None, ts(60))
        .expect("quiesced"));
    let wrong = PlaybackTimelineBinding::new(
        Some(SequenceId::new()),
        value.timeline_revision + 1,
        value.position.time_base,
        value.end_frame,
    )
    .expect("foreign Sequence metadata");
    assert_eq!(
        value.finish_native_audio_control_hold_reprime(ticket, wrong, ts(70)),
        Err(PlaybackError::InvalidNativeAudioControlHold)
    );
    assert_eq!(value.native_audio_control_hold_ticket(), Some(ticket));
    assert_eq!(native_hold_sample(&value, ts(70)), 1920);
}

#[test]
fn native_scope_reprime_cannot_restart_later_user_pause_seek_or_stop() {
    for choice in 0..3 {
        let mut value = native_hold_audio_engine();
        let ticket = value.hold_for_native_audio_control(31, None, ts(40)).expect("hold");
        assert!(value
            .finalize_native_audio_control_hold(ticket, None, ts(50))
            .expect("quiesced"));
        let binding = PlaybackTimelineBinding::new(
            value.sequence_id,
            value.timeline_revision + 1,
            value.position.time_base,
            value.end_frame,
        )
        .expect("revision");
        match choice {
            0 => {
                value.pause(ts(60)).expect("human pause");
            }
            1 => {
                value
                    .seek(FramePosition::new(17, value.position.time_base), ts(60))
                    .expect("human seek");
            }
            _ => {
                value.stop(ts(60)).expect("human stop");
            }
        }
        let snapshot = value.snapshot();
        assert!(!value
            .finish_native_audio_control_hold_reprime(ticket, binding, ts(70))
            .expect("historical completion is not current intent"));
        assert_eq!(value.snapshot().state, snapshot.state);
        assert_eq!(value.snapshot().epoch, snapshot.epoch);
        assert_eq!(value.snapshot().position, snapshot.position);
    }
}
