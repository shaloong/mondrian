use super::*;

const H264_B_FRAMES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/small/h264-bframes.mp4"
));

#[test]
#[ignore = "requires the 72-frame, 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_cancel_while_selecting_the_retained_tail() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let mode = PreviewDecodeAccessMode::PlaybackCursor;
    for target in [2968, 2958] {
        let mut context = PreviewDecodeSessionContext::new();
        let first = PreviewDecodeRequest::new(
            &path,
            SourceSampleTarget::covering(mondrian_core::TimelineTime::new(285, 96).unwrap()),
            mode,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_max_size(Some(640), Some(640))
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_field_processing(PreviewSourceFieldProcessing::Progressive);
        context.decode_cancellable(first, || false).unwrap();
        let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
        assert!(session.reached_eof);
        session.rebind_output_contract(session.representation, None, None);
        let direction = PreviewPlaybackDirection::Forward;
        let policy = PreviewDecodeAccessPolicy::for_access_mode(mode);
        let candidates = session.take_forward_candidates(target, policy, direction).unwrap();
        let interval = candidates.before().unwrap().extent;
        assert_eq!(interval.start_pts, 2958);
        assert!(interval.covers(target));
        let lease = PreviewDecodeSessionOutputLease::acquire(
            &session.family_native_outputs,
            &session.session_native_outputs,
        )
        .unwrap();
        let result = session
            .decode_forward_until(
                candidates,
                target,
                policy,
                direction,
                &lease,
                &mut PreviewSeekResolution::default(),
                &|| true,
            )
            .unwrap();
        assert!(result.canceled);
    }
}

#[test]
#[ignore = "requires the 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_exact_budget_is_not_a_terminal_frame_boundary() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    // Single-thread decode exposes one picture per packet. After the
    // initial picture, 50 ms is inside the second declared duration but
    // the one-packet budget cannot observe its successor or EOF.
    let mut context = PreviewDecodeSessionContext::observed_bootstrap()
        .0
        .with_decoder_thread_limit(1)
        .build();
    let mode = PreviewDecodeAccessMode::PlaybackCursor;
    let first = PreviewDecodeRequest::new(
        &path,
        SourceSampleTarget::covering(mondrian_core::TimelineTime::ZERO),
        mode,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
    )
    .with_fingerprint(MediaFileFingerprint::capture(&path))
    .with_field_processing(PreviewSourceFieldProcessing::Progressive);
    context.decode_cancellable(first, || false).unwrap();
    let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
    let direction = PreviewPlaybackDirection::Forward;
    let mut policy = PreviewDecodeAccessPolicy::for_access_mode(mode);
    policy.forward_decode_budget_frames = 1;
    let candidates = session.take_forward_candidates(50, policy, direction).unwrap();
    let lease = PreviewDecodeSessionOutputLease::acquire(
        &session.family_native_outputs,
        &session.session_native_outputs,
    )
    .unwrap();
    let result = session.decode_forward_until(
        candidates,
        50,
        policy,
        direction,
        &lease,
        &mut PreviewSeekResolution::default(),
        &|| false,
    );
    assert!(!session.reached_eof);
    match result {
        Err(MondrianError::DecodeBudgetExhausted { budget_frames: 1, .. }) => {}
        Err(error) => panic!("unexpected decode failure: {error}"),
        Ok(frame) => panic!("unproven duration accepted: {:?}", frame.selected_extent),
    }
}

#[test]
#[ignore = "requires the actual 4K60 Main10 fixture with a four-second GOP and native hardware decode"]
fn native_long_gop_scrub_produces_frame_within_hot_budget() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_REALTIME_4K60_MEDIA_PATH").expect("explicit long-GOP media"),
    );
    let mut context = PreviewDecodeSessionContext::new();
    let request_for = |index, mode| {
        let mut request = PreviewDecodeRequest::new(
            &path,
            SourceSampleTarget::covering(mondrian_core::TimelineTime::new(index, 60).unwrap()),
            mode,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_field_processing(PreviewSourceFieldProcessing::Progressive)
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_adaptive_hints(PreviewDecodeAdaptiveHints {
            scrub_class: PreviewScrubAdaptiveClass::HotRegion,
            ..PreviewDecodeAdaptiveHints::default()
        })
        .with_hardware_decode_request(PreviewHardwareDecodeRequest::RequireGpuResident);
        request.representation = PreviewDecodeRepresentation::NativeSurface;
        request
    };
    for index in [79, 197, 321, 79] {
        let outcome = context
            .decode_cancellable(
                request_for(index, PreviewDecodeAccessMode::ScrubCursor),
                || false,
            )
            .unwrap_or_else(|error| panic!("bounded scrub at {index} must present: {error}"));
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("bounded scrub must retain the hardware decode path");
        };
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        assert!(frame.diagnostics.selected_pts.is_some());
        assert!(
            frame.diagnostics.decoded_frame_count <= frame.diagnostics.forward_decode_budget_frames
        );
        drop(frame);

        let outcome = context
            .decode_cancellable(
                request_for(index, PreviewDecodeAccessMode::RandomAccessStillFrame),
                || false,
            )
            .unwrap_or_else(|error| panic!("exact settlement at {index} must decode: {error}"));
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("exact settlement must retain the hardware decode path");
        };
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        assert_eq!(
            frame.diagnostics.selected_pts,
            frame.diagnostics.requested_pts
        );
        assert!(!frame.diagnostics.temporal_approximation);
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires actual VideoToolbox and the sixty-frame Main10 motion/B fixture"]
fn direct_main10_session_preserves_seek_cancel_and_reopen_authority() {
    let path = PathBuf::from(
        std::env::var("MONDRIAN_HEVC_VT_TEST_MEDIA_PATH").expect("explicit Main10 fixture"),
    );
    assert_native_hevc_session_contract(
        &path,
        DecodedVideoSurfaceFormat::P010,
        ColorSpace::Rec2100Pq,
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires actual VideoToolbox and six SDR/PQ/HLG HEVC 422/444 motion/B fixtures"]
fn direct_hevc_range_extensions_sessions_preserve_seek_cancel_and_reopen_authority() {
    let fixtures = std::env::var_os("MONDRIAN_MACOS_HEVC_REXT_FIXTURES")
        .expect("explicit SDR/PQ/HLG fixtures for 422, then 444");
    let paths: Vec<_> = std::env::split_paths(&fixtures).collect();
    assert_eq!(paths.len(), 6);
    let colors = [
        ColorSpace::Rec709,
        ColorSpace::Rec2100Pq,
        ColorSpace::Rec2100Hlg,
    ];
    for (index, path) in paths.iter().enumerate() {
        let format = if index < 3 {
            DecodedVideoSurfaceFormat::P210
        } else {
            DecodedVideoSurfaceFormat::P410
        };
        assert_native_hevc_session_contract(path, format, colors[index % 3]);
    }
}

#[cfg(target_os = "macos")]
fn assert_native_hevc_session_contract(
    path: &Path,
    expected_surface: DecodedVideoSurfaceFormat,
    source_color: ColorSpace,
) {
    let mut context = PreviewDecodeSessionContext::new();
    let request_for = |index| {
        let mut request = PreviewDecodeRequest::new(
            path,
            SourceSampleTarget::covering(mondrian_core::TimelineTime::new(index, 30).unwrap()),
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewSourceColorContract::automatic(source_color, DecodedVideoRange::Limited),
        )
        .with_field_processing(PreviewSourceFieldProcessing::Progressive)
        .with_fingerprint(MediaFileFingerprint::capture(path))
        .with_hardware_decode_request(PreviewHardwareDecodeRequest::RequireGpuResident);
        request.representation = PreviewDecodeRepresentation::NativeSurface;
        request
    };
    for index in [0, 1, 17, 59, 2, 29, 0] {
        let outcome = context.decode_cancellable(request_for(index), || false).unwrap();
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("ten-bit HEVC native demand must never fall back to CPU")
        };
        assert_eq!(
            frame.diagnostics.path,
            PreviewDecodePath::InProcessVideoToolboxNative
        );
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        assert_eq!(
            frame.diagnostics.selected_pts,
            frame.diagnostics.requested_pts
        );
        assert_eq!(frame.surface_format, expected_surface);
        assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 10);
        assert!(!frame.diagnostics.hardware_decode_cpu_transfer_observed);
        assert!(!frame.diagnostics.cpu_resident);
        assert!(frame.handle.cv_pixel_buffer().is_some());
        drop(frame);
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
    }
    assert!(matches!(
        context.decode_cancellable(request_for(3), || true).unwrap(),
        PreviewDecodeOutcome::Canceled(_)
    ));
    let observer = context.execution_observer.clone();
    let canceled = context
        .decode_cancellable(request_for(5), move || {
            observer.snapshot().stage == PreviewDecodeExecutionStage::FrameMaterialization
        })
        .unwrap();
    assert!(matches!(canceled, PreviewDecodeOutcome::Canceled(_)));
    assert!(context
        .sessions
        .playback
        .iter()
        .flatten()
        .all(|session| session.last_pts.is_none()));
    let PreviewDecodeOutcome::NativeGpuFrame(frame) =
        context.decode_cancellable(request_for(5), || false).unwrap()
    else {
        panic!("ten-bit HEVC native retry")
    };
    assert!(frame.diagnostics.seek_performed);
    assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
    drop(frame);
    context.clear();
    let PreviewDecodeOutcome::NativeGpuFrame(frame) =
        context.decode_cancellable(request_for(0), || false).unwrap()
    else {
        panic!("ten-bit HEVC native reopen")
    };
    assert_eq!(
        frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Opened
    );
    drop(frame);
    context.clear();
    assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
    eprintln!("{expected_surface:?} HEVC production session: seven seeks, before/mid cancellation, retry, reopen, zero output residual");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires real VideoToolbox and an explicit sixteen-frame ProRes 4444 fixture"]
fn direct_prores_session_preserves_seek_cancel_and_reopen_authority() {
    let path = PathBuf::from(
        std::env::var("MONDRIAN_PRORES_VT_SESSION_MEDIA_PATH")
            .expect("explicit sixteen-frame 30 fps fixture is required"),
    );
    ensure_ffmpeg_initialized(&path).unwrap();
    let mut context = PreviewDecodeSessionContext::new();
    let request_for = |index| {
        let mut request = PreviewDecodeRequest::new(
            &path,
            SourceSampleTarget::covering(mondrian_core::TimelineTime::new(index, 30).unwrap()),
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_field_processing(PreviewSourceFieldProcessing::Progressive)
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_hardware_decode_request(PreviewHardwareDecodeRequest::RequireGpuResident);
        request.representation = PreviewDecodeRepresentation::NativeSurface;
        request
    };
    let mut backward_seeks = 0;
    let mut previous_index = 0;
    let mut forward_reuses = 0;
    for index in [0, 1, 15, 2, 0] {
        let outcome = context.decode_cancellable(request_for(index), || false).unwrap();
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("native request must never return a CPU fallback");
        };
        assert_eq!(
            frame.diagnostics.path,
            PreviewDecodePath::InProcessVideoToolboxNative
        );
        assert_eq!(
            frame.diagnostics.hw_accel_backend,
            HwAccelBackend::VideoToolbox
        );
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        assert_eq!(
            frame.diagnostics.selected_pts,
            frame.diagnostics.requested_pts
        );
        assert_eq!(frame.surface_format, DecodedVideoSurfaceFormat::Yuva444sp16);
        assert!(!frame.diagnostics.cpu_resident);
        assert!(!frame.diagnostics.hardware_decode_cpu_transfer_observed);
        assert!(frame.handle.cv_pixel_buffer().is_some());
        eprintln!(
            "native session frame={index} seek={} forward_reused={}",
            frame.diagnostics.seek_performed, frame.diagnostics.forward_reused
        );
        if index < previous_index && frame.diagnostics.seek_performed {
            backward_seeks += 1;
        }
        previous_index = index;
        forward_reuses += usize::from(frame.diagnostics.forward_reused);
        drop(frame);
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
        if index == 15 {
            // Selecting the final frame can finish before demux EOF.
            // An out-of-extent request must actually drain to EOF and fail
            // exact selection, without substituting the final picture.
            let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
            let beyond_end = session.decode_at(
                SourceSampleTarget::covering(mondrian_core::TimelineTime::new(16, 30).unwrap()),
                PreviewDecodeAccessMode::PlaybackCursor,
                PreviewDecodeAdaptiveHints::default(),
                &|| false,
            );
            assert!(beyond_end.is_err());
            assert!(session.reached_eof);
        }
    }
    assert!(backward_seeks > 0, "must exercise a real backward seek");
    assert!(forward_reuses > 0);
    assert!(matches!(
        context.decode_cancellable(request_for(3), || true).unwrap(),
        PreviewDecodeOutcome::Canceled(_)
    ));
    let observer = context.execution_observer.clone();
    let canceled = context
        .decode_cancellable(request_for(5), move || {
            observer.snapshot().stage == PreviewDecodeExecutionStage::FrameMaterialization
        })
        .unwrap();
    assert!(matches!(canceled, PreviewDecodeOutcome::Canceled(_)));
    assert!(context
        .sessions
        .playback
        .iter()
        .flatten()
        .all(|session| session.last_pts.is_none()));
    assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
    let outcome = context.decode_cancellable(request_for(5), || false).unwrap();
    let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
        panic!("native retry")
    };
    assert!(frame.diagnostics.seek_performed);
    assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
    drop(frame);
    context.clear();
    assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
    let outcome = context.decode_cancellable(request_for(0), || false).unwrap();
    let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
        panic!("native reopen")
    };
    assert_eq!(
        frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Opened
    );
    assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
    drop(frame);
    context.clear();
    assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
}

#[test]
fn prores_default_threading_outputs_each_packet_without_future_frames() {
    let directory = tempfile::tempdir().expect("ProRes fixture directory");
    let path = directory.path().join("intra.mov");
    let output = crate::ffmpeg_command()
        .expect("admit fixture encoder")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-n",
            "-filter_threads",
            "1",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=128x64:r=30",
            "-frames:v",
            "2",
            "-c:v",
            "prores_ks",
            "-profile:v",
            "4",
            "-pix_fmt",
            "yuv444p10le",
            "-threads",
            "1",
        ])
        .arg(&path)
        .output()
        .expect("encode ProRes fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    ensure_ffmpeg_initialized(&path).expect("initialize FFmpeg");
    let mut input = ffmpeg::format::input(&path).expect("open fixture");
    let parameters = input.stream(0).expect("video stream").parameters();
    let kind = super::super::default_decoder_threading_kind(
        ffmpeg::codec::Id::PRORES,
        HwAccelBackend::None,
    );
    let mut decoder = preview_decode_context_from_parameters(
        parameters.clone(),
        ffmpeg::codec::threading::Config { kind: kind.to_ffmpeg(), count: 3 },
        input.stream(0).expect("video stream").time_base(),
        &path,
    )
    .expect("production context")
    .decoder()
    .video()
    .expect("production decoder");
    let mut reference = preview_decode_context_from_parameters(
        parameters,
        ffmpeg::codec::threading::Config {
            kind: ffmpeg::codec::threading::Type::None,
            count: 1,
        },
        input.stream(0).expect("video stream").time_base(),
        &path,
    )
    .expect("reference context")
    .decoder()
    .video()
    .expect("reference decoder");
    for _ in 0..2 {
        let mut packet = ffmpeg::Packet::empty();
        packet.read(&mut input).expect("one complete intra picture");
        decoder.send_packet(&packet).expect("submit production picture");
        reference.send_packet(&packet).expect("submit reference picture");
        let mut actual = ffmpeg::util::frame::video::Video::empty();
        let mut expected = ffmpeg::util::frame::video::Video::empty();
        decoder
            .receive_frame(&mut actual)
            .expect("an intra picture must not require future packets or EOF");
        reference.receive_frame(&mut expected).expect("reference picture");
        assert_eq!(actual.pts(), expected.pts());
        assert_eq!(actual.format(), expected.format());
        for plane in 0..3 {
            for row in 0..64 {
                let a = row * actual.stride(plane);
                let e = row * expected.stride(plane);
                assert_eq!(
                    &actual.data(plane)[a..a + 256],
                    &expected.data(plane)[e..e + 256]
                );
            }
        }
    }
}

fn empty_sessions() -> PreviewDecodeSessions {
    PreviewDecodeSessions {
        playback: Vec::new(),
        interactive: Vec::new(),
        cpu_still: None,
        retired_sources: Vec::new(),
    }
}

fn retained_candidate(start_pts: i64, duration_pts: i64) -> RetainedDecodedCandidate {
    RetainedDecodedCandidate {
        extent: DecodedTemporalExtent::from_duration(start_pts, duration_pts),
        frame: RetainedDecodedFrame(ffmpeg::util::frame::video::Video::empty()),
    }
}

#[test]
fn isolated_demux_termination_retires_instead_of_flushing_the_session() {
    assert!(cancellation_requires_session_retirement(
        PreviewDecodeCancellation::isolated_demux_termination(
            PreviewDecodeCancellationCheckpoint::PacketRead,
        )
    ));
    assert!(!cancellation_requires_session_retirement(
        PreviewDecodeCancellation::cooperative(PreviewDecodeCancellationCheckpoint::Codec)
    ));
    assert!(!cancellation_requires_session_retirement(
        PreviewDecodeCancellation::ffmpeg_interrupt(
            PreviewDecodeCancellationCheckpoint::PacketRead,
        )
    ));
}

#[test]
fn gpu_scrub_and_exact_share_the_first_locality_slot() {
    let mut sessions = empty_sessions();
    let request = PreviewHardwareDecodeRequest::PreferGpuResident;

    assert_eq!(
        sessions.available_slot(PreviewDecodeAccessMode::ScrubCursor, request, 4, |_| false),
        Some(PreviewDecodeSessionSlot::Interactive(0))
    );
    assert_eq!(
        sessions.available_slot(
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            request,
            4,
            |_| false,
        ),
        Some(PreviewDecodeSessionSlot::Interactive(0))
    );
}

#[test]
fn interactive_reuses_matching_idle_session_before_replacing_another_source() {
    let root = tempfile::tempdir().expect("tempdir");
    let first = root.path().join("first.mp4");
    let second = root.path().join("second.mp4");
    for path in [&first, &second] {
        std::fs::write(path, H264_B_FRAMES).expect("write fixture");
    }
    let mut context = PreviewDecodeSessionContext::new();
    let mut first_output = None;
    for index in 0..3 {
        let path = if index == 0 { &first } else { &second };
        let request = PreviewDecodeRequest::new(
            path,
            SourceSampleTarget::covering(TimelineTime::new(index + 2, 25).expect("time")),
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_max_size(Some(64), Some(64));
        let outcome = context.decode_cancellable(request, || false).expect("decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("software fixture must produce a frame");
        };
        if index == 2 {
            assert_eq!(
                frame.diagnostics.session_disposition,
                PreviewDecodeSessionDisposition::Reused
            );
        }
        drop(frame);
        if index == 0 {
            // Exercise the production output counter, without claiming a
            // physical GPU lease: the first slot is occupied at B admission.
            let session = context.sessions.interactive[0].as_ref().expect("first session");
            first_output = Some(
                PreviewDecodeSessionOutputLease::acquire(
                    context.resources.native_output_tracker(),
                    &session.session_native_outputs,
                )
                .expect("output lease"),
            );
        } else if index == 1 {
            assert_eq!(context.resident_session_count(), 2);
            drop(first_output.take());
        }
    }
    let matching_session = context.sessions.interactive[1].as_ref().expect("second session");
    assert_eq!(matching_session.path, second);
    let matching_output = PreviewDecodeSessionOutputLease::acquire(
        context.resources.native_output_tracker(),
        &matching_session.session_native_outputs,
    )
    .expect("matching output lease");
    assert_eq!(
        context.sessions.available_slot(
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewHardwareDecodeRequest::Auto,
            8,
            |session| session.path == second,
        ),
        Some(PreviewDecodeSessionSlot::Interactive(0)),
        "a contract match must not bypass an outstanding native output"
    );
    drop(matching_output);
    context.clear();
    assert!(context.native_outputs_released());
}

#[test]
fn scrub_reuses_released_matching_playback_session() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("playback-to-scrub.mp4");
    std::fs::write(&path, H264_B_FRAMES).expect("write fixture");
    let mut context = PreviewDecodeSessionContext::new();
    let source_color =
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited);

    let playback = context
        .decode_cancellable(
            PreviewDecodeRequest::new(
                &path,
                SourceSampleTarget::covering(TimelineTime::new(2, 25).expect("time")),
                PreviewDecodeAccessMode::PlaybackCursor,
                source_color,
            )
            .with_max_size(Some(64), Some(64)),
            || false,
        )
        .expect("playback decode");
    drop(playback);
    assert_eq!(context.resident_session_count(), 1);
    let playback_session = context.sessions.playback[0].as_ref().expect("playback session");
    let outstanding_playback = PreviewDecodeSessionOutputLease::acquire(
        context.resources.native_output_tracker(),
        &playback_session.session_native_outputs,
    )
    .expect("output lease");
    assert_eq!(
        context.sessions.available_slot(
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewHardwareDecodeRequest::Auto,
            8,
            |session| session.path == path,
        ),
        None,
        "an access-mode transition must wait for the matching decoder output"
    );
    drop(outstanding_playback);

    let scrub = context
        .decode_cancellable(
            PreviewDecodeRequest::new(
                &path,
                SourceSampleTarget::covering(TimelineTime::new(4, 25).expect("time")),
                PreviewDecodeAccessMode::ScrubCursor,
                source_color,
            )
            .with_max_size(Some(64), Some(64)),
            || false,
        )
        .expect("scrub decode");
    let PreviewDecodeOutcome::FloatFrame(frame) = scrub else {
        panic!("software fixture must produce a frame");
    };
    assert_eq!(
        frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert_eq!(
        context.resident_session_count(),
        1,
        "an access-mode transition must not open a second matching decoder"
    );
    drop(frame);

    let playback_again = context
        .decode_cancellable(
            PreviewDecodeRequest::new(
                &path,
                SourceSampleTarget::covering(TimelineTime::new(5, 25).expect("time")),
                PreviewDecodeAccessMode::PlaybackCursor,
                source_color,
            )
            .with_max_size(Some(64), Some(64)),
            || false,
        )
        .expect("second playback decode");
    let PreviewDecodeOutcome::FloatFrame(frame) = playback_again else {
        panic!("software fixture must produce a frame");
    };
    assert_eq!(
        frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert_eq!(context.resident_session_count(), 1);
}

#[test]
fn interactive_slots_grow_to_the_resource_grant() {
    assert_eq!(
        select_interactive_session_slot([false, false].into_iter(), 2, 4),
        Some(PreviewDecodeSessionSlot::Interactive(2))
    );
    assert_eq!(
        select_interactive_session_slot([false, true].into_iter(), 2, 4),
        Some(PreviewDecodeSessionSlot::Interactive(1))
    );
    assert_eq!(
        select_interactive_session_slot([false; 4].into_iter(), 4, 4),
        None
    );
}

#[test]
fn cpu_exact_keeps_a_physically_separate_slot() {
    let mut sessions = empty_sessions();
    let cpu_slot = sessions
        .available_slot(
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewHardwareDecodeRequest::Auto,
            4,
            |_| false,
        )
        .expect("CPU still slot should be available");
    assert_eq!(cpu_slot, PreviewDecodeSessionSlot::CpuStill);
}

#[test]
fn realtime_access_modes_keep_dedicated_bounded_slots() {
    let mut sessions = empty_sessions();
    assert_eq!(
        sessions.available_playback_slot(4, |_| false),
        Some(PreviewDecodeSessionSlot::Playback(0))
    );
    assert_eq!(
        sessions.available_playback_slot(4, |_| false),
        Some(PreviewDecodeSessionSlot::Playback(1))
    );
    assert_eq!(
        sessions.available_slot(
            PreviewDecodeAccessMode::ScrubCursor,
            PreviewHardwareDecodeRequest::PreferGpuResident,
            4,
            |_| false,
        ),
        Some(PreviewDecodeSessionSlot::Interactive(0))
    );
}

#[test]
fn family_resource_units_are_conservatively_partitioned_per_worker() {
    let config = PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(16, 2);
    assert_eq!(config.max_interactive_sessions_per_worker(), 8);
    assert_eq!(config.max_playback_sessions_per_worker(), 8);
    let minimum = PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(1, 2);
    assert_eq!(minimum.max_interactive_sessions_per_worker(), 1);
    assert_eq!(minimum.max_playback_sessions_per_worker(), 1);
}

#[test]
fn context_clear_retires_sessions_without_erasing_family_output_evidence() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("context-clear-output-evidence.mp4");
    std::fs::write(&path, H264_B_FRAMES).expect("write synthetic H.264 fixture");
    let resources = PreviewDecodeWorkerResources::default();
    let mut context = PreviewDecodeSessionContext::with_worker_resources(resources.clone());
    let request = PreviewDecodeRequest::new(
        path.as_path(),
        SourceSampleTarget::covering(TimelineTime::ZERO),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
    )
    .with_max_size(Some(64), Some(64));
    context
        .decode_cancellable(request, || false)
        .expect("fixture must create one decoder Session");
    assert_eq!(context.resident_session_count(), 1);

    let session_tracker = PreviewNativeOutputTracker::default();
    let output = PreviewDecodeSessionOutputLease::acquire(
        resources.native_output_tracker(),
        &session_tracker,
    )
    .expect("logical native output evidence");
    assert!(!context.native_outputs_released());

    context.clear();
    assert_eq!(context.resident_session_count(), 0);
    assert!(!context.native_outputs_released());

    drop(output);
    assert!(context.native_outputs_released());
}

#[test]
fn packet_source_execution_family_tracks_worker_availability_only() {
    assert!(!packet_source_execution_family_matches(false, true));
    assert!(packet_source_execution_family_matches(true, true));
    assert!(packet_source_execution_family_matches(false, false));
    assert!(!packet_source_execution_family_matches(true, false));
}

#[test]
fn temporal_lookahead_is_retained_only_beyond_the_selected_frame() {
    let selected = DecodedTemporalExtent::from_duration(100, 20);
    let mut candidates = RetainedDecodedCandidateWindow::new(100);
    candidates.seed(retained_candidate(100, 20));
    candidates.seed(retained_candidate(120, 20));
    let retained = candidates
        .take_successor(selected)
        .expect("decoded successor must survive the selection boundary");
    assert_eq!(retained.extent.start_pts, 120);
    assert!(candidates.after().is_none());

    let mut selected_after = RetainedDecodedCandidateWindow::new(100);
    selected_after.seed(retained_candidate(120, 20));
    assert!(selected_after
        .take_successor(DecodedTemporalExtent::from_duration(120, 20))
        .is_none());
}

#[test]
fn only_the_drained_final_candidate_can_confirm_its_finite_duration() {
    let mut candidates = RetainedDecodedCandidateWindow::new(120);
    candidates.seed(retained_candidate(120, 40));
    let initial = candidates.before().unwrap().extent;
    candidates.confirm_terminal_duration(false, Some(120));
    assert_eq!(candidates.before().unwrap().extent, initial);
    candidates.confirm_terminal_duration(true, Some(160));
    assert_eq!(candidates.before().unwrap().extent, initial);
    candidates.confirm_terminal_duration(true, Some(120));
    let terminal = candidates.before().unwrap().extent;
    assert_eq!(
        terminal.source,
        PreviewTemporalExtentSource::TerminalDuration
    );
    assert_eq!(terminal.end_pts(), Some(160));
    assert!(terminal.covers(159));
    assert!(!terminal.covers(160));
}

#[test]
fn drained_lookahead_keeps_the_nearest_boundary_without_an_extra_surface() {
    let mut candidates = RetainedDecodedCandidateWindow::new(100);
    candidates.seed(retained_candidate(120, 40));
    let frame = ffmpeg::util::frame::video::Video::empty();
    let mut last = Some(120);
    for pts in [160, 140, 180] {
        assert!(candidates
            .observe(pts, &frame, Path::new("lookahead.mkv"), &mut last)
            .unwrap()
            .is_none());
    }
    let next = candidates.after().unwrap().extent;
    assert_eq!(last, Some(180));
    assert_eq!(
        next,
        DecodedTemporalExtent::from_duration(120, 40).with_successor(140)
    );
    assert!(retained_selection_is_exact_and_confirmed(
        139,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(next),
        None,
    ));
    assert!(select_decoded_temporal_candidate(
        140,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(next),
        Some(DecodedTemporalExtent::point(180)),
    )
    .is_none());
}

#[test]
fn candidate_window_keeps_extrema_under_non_monotonic_output() {
    let mut candidates = RetainedDecodedCandidateWindow::new(110);
    for candidate in [
        retained_candidate(130, 1),
        retained_candidate(80, 1),
        retained_candidate(120, 1),
        retained_candidate(100, 1),
        retained_candidate(90, 1),
        retained_candidate(140, 1),
    ] {
        candidates.insert(candidate, true);
    }

    assert_eq!(
        candidates.before().map(|value| value.extent.start_pts),
        Some(100)
    );
    assert_eq!(
        candidates.after().map(|value| value.extent.start_pts),
        Some(120)
    );
    assert_eq!(candidates.after().unwrap().extent.end_pts(), Some(130));

    let mut high_water = None;
    for pts in [130, 80, 120, 100, 140] {
        advance_decoded_pts_high_water(&mut high_water, pts);
    }
    assert_eq!(high_water, Some(140));
}

#[test]
fn retained_neighbors_keep_exact_target_and_first_equal_seed() {
    let reverse = [
        retained_candidate(130, 1),
        retained_candidate(80, 1),
        retained_candidate(110, 10),
    ];
    let playback = [
        retained_candidate(120, 1),
        retained_candidate(100, 1),
        retained_candidate(110, 40),
        retained_candidate(140, 1),
    ];
    let window = RetainedDecodedCandidateWindow::new(110);
    let [before, after] = window.retained_neighbors(reverse.iter().chain(&playback));
    assert!(std::ptr::eq(before.unwrap(), &reverse[2]));
    assert!(std::ptr::eq(after.unwrap(), &playback[0]));
}

#[test]
fn duplicate_pts_keep_first_for_scrub_but_fail_exact_closed() {
    let mut candidates = RetainedDecodedCandidateWindow::new(100);
    candidates.insert(retained_candidate(100, 10), true);
    candidates.insert(retained_candidate(100, 40), true);

    assert_eq!(
        candidates.before().map(|value| value.extent.duration_pts),
        Some(Some(10))
    );
    assert!(candidates
        .validate_exact_ordering(
            Path::new("duplicate-pts.mov"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        )
        .is_err());
    candidates
        .validate_exact_ordering(
            Path::new("duplicate-pts.mov"),
            PreviewDecodeAccessMode::ScrubCursor,
        )
        .expect("scrub uses the deterministic first duplicate candidate");
}
