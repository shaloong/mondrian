use super::decode_session::{external_exact_frame_is_publishable, finalize_preview_decode_outcome};

#[test]
fn decoded_picture_admission_rejects_corruption_and_error_concealment() {
    let path = Path::new("integrity-contract.mpeg");
    let mut frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);
    frame.set_pts(Some(42));
    super::validate_decoded_picture_integrity(&frame, path).expect("clean picture");
    for (flags, errors) in [
        (ffmpeg::ffi::AV_FRAME_FLAG_CORRUPT, 0),
        (0, 1),
        (0, 2),
        (0, 4),
        (0, 8),
        (0, 16),
    ] {
        // SAFETY: this test exclusively owns the frame.
        unsafe {
            (*frame.as_mut_ptr()).flags = flags;
            (*frame.as_mut_ptr()).decode_error_flags = errors;
        }
        let error = super::validate_decoded_picture_integrity(&frame, path).unwrap_err();
        assert!(error.to_string().contains("corrupt/error-concealed"));
        assert!(error.to_string().contains("42"));
    }
    unsafe {
        (*frame.as_mut_ptr()).flags = ffmpeg::ffi::AV_FRAME_FLAG_TOP_FIELD_FIRST;
        (*frame.as_mut_ptr()).decode_error_flags = 0;
    }
    super::validate_decoded_picture_integrity(&frame, path).expect("scan flags are not corruption");
}
use super::{
    apply_preview_codec_threading_policy, clear_thread_local_preview_decode_session,
    convert_decoded_to_rgba, decode_preview_frame_cancellable,
    decoded_native_surface_format_from_software_format, decoded_surface_format_from_pixel,
    decoded_temporal_candidate_within_selection_distance, decoded_video_sampling_from_frame,
    default_decoder_threads_for_access_mode, duration_only_selection_is_unconfirmed, duration_us,
    exact_seek_non_reference_discard_until_pts, forward_decode_work_units,
    materialize_decoded_frame, preview_create_rgba_scaler, preview_decode_interrupt_callback,
    preview_external_ffmpeg_cpu_rgba_allowed_for_access_mode, preview_hardware_extra_frames,
    resolve_cpu_rgba_contract, retained_selection_is_exact_and_confirmed,
    run_external_decode_command_cancellable, select_decoded_temporal_candidate,
    temporal_selection_is_approximate, CpuYuvChromaPlaneLayout, CpuYuvChromaPlanes,
    DecodedRgbaFrameContract, DecodedTemporalCandidate, DecodedTemporalExtent,
    FfmpegNativeDecodedFrameResource, FfmpegNativeDecodedFrameResourceError, MediaFileChangeStamp,
    MediaFileFingerprint, MediaFileObjectIdentity, PreviewDecodeAccessMode,
    PreviewDecodeAccessPolicy, PreviewDecodeAdaptiveHints, PreviewDecodeBackend,
    PreviewDecodeCancellation, PreviewDecodeCancellationCheckpoint,
    PreviewDecodeCancellationSource, PreviewDecodeDiagnostics, PreviewDecodeExecutionObserver,
    PreviewDecodeExecutionPath, PreviewDecodeExecutionStage, PreviewDecodeInterruptState,
    PreviewDecodeOutcome, PreviewDecodePath, PreviewDecodeRepresentation, PreviewDecodeRequest,
    PreviewDecodeSeekStrategy, PreviewDecodeSessionContext, PreviewDecodeSessionDisposition,
    PreviewDecodeSource, PreviewDecodeStageDurations, PreviewDecodeThreadingConfig,
    PreviewDecodeThreadingKind, PreviewDecodedFramePayload, PreviewHardwareDecodeBlocker,
    PreviewHardwareDecodeCpuTransferStatus, PreviewHardwareDecodeDecision,
    PreviewHardwareDecodePlan, PreviewHardwareDecodeRequest, PreviewIsolatedDemuxExecutionEvidence,
    PreviewNativeDecodeFallback, PreviewNativeDecodedFrame, PreviewNativeDecodedFrameError,
    PreviewNativeDecodedFrameHandle, PreviewNativeDecodedFrameResource, PreviewPlaybackRing,
    PreviewScrubAdaptiveClass, PreviewSeekIndex, PreviewSeekIndexCache,
    PreviewSeekIndexCachePolicy, PreviewSeekIndexDiagnostics, PreviewSeekIndexSource,
    PreviewSeekResolution, PreviewSourceColorContract, RgbaFrame,
    PREVIEW_EXACT_FORWARD_DECODE_BUDGET_FRAMES, PREVIEW_NATIVE_DECODE_EXTRA_HW_FRAMES,
    PREVIEW_PLAYBACK_FORWARD_REUSE_FRAMES, PREVIEW_SCRUB_FORWARD_DECODE_BUDGET_FRAMES,
    PREVIEW_SCRUB_FORWARD_REUSE_FRAMES, PREVIEW_SCRUB_HOT_FORWARD_DECODE_BUDGET_FRAMES,
    PREVIEW_SCRUB_UNINDEXED_FORWARD_DECODE_BUDGET_FRAMES,
};
#[cfg(mondrian_ffmpeg_7_1)]
use crate::d3d12va_abi::{AvD3D12VaFrame, AvD3D12VaSyncContext};
use crate::decoder::{
    DecodedFrameResidency, DecodedGpuFrameHandleKind, DecodedVideoChromaLocation,
    DecodedVideoMatrix, DecodedVideoRange, DecodedVideoSampling, DecodedVideoSurfaceFormat,
    HwAccelBackend,
};
use crate::{DecodedRgbaEncoding, DecodedVideoRangeContract};
use ffmpeg_next as ffmpeg;
use mondrian_core::types::ColorSpace;
use mondrian_core::{
    MondrianError, Rational, SourceSampleTarget, TimelineTime, VideoCodec, VideoCodecProfile,
};
use serde::Serialize;
use std::any::Any;
use std::ffi::c_void;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct ThreadLocalPreviewDecodeSessionGuard;

impl ThreadLocalPreviewDecodeSessionGuard {
    fn new() -> Self {
        clear_thread_local_preview_decode_session();
        Self
    }
}

impl Drop for ThreadLocalPreviewDecodeSessionGuard {
    fn drop(&mut self) {
        clear_thread_local_preview_decode_session();
    }
}

fn synthetic_file_fingerprint(
    len: u64,
    modified_secs: u64,
    modified_nanos: u32,
) -> MediaFileFingerprint {
    MediaFileFingerprint {
        len: Some(len),
        modified_secs: Some(modified_secs),
        modified_nanos: Some(modified_nanos),
        object_identity: Some(MediaFileObjectIdentity::Unix {
            device: 1,
            inode: len ^ modified_secs,
        }),
        change_stamp: Some(MediaFileChangeStamp::Unix {
            seconds: modified_secs as i64,
            nanoseconds: i64::from(modified_nanos),
        }),
    }
}

#[test]
fn gpu_resident_decode_reserves_external_hardware_frame_leases() {
    assert_eq!(
        preview_hardware_extra_frames(
            PreviewHardwareDecodeRequest::PreferGpuResident,
            HwAccelBackend::Vaapi
        ),
        PREVIEW_NATIVE_DECODE_EXTRA_HW_FRAMES
    );
    assert_eq!(
        preview_hardware_extra_frames(
            PreviewHardwareDecodeRequest::RequireGpuResident,
            HwAccelBackend::Vaapi
        ),
        PREVIEW_NATIVE_DECODE_EXTRA_HW_FRAMES
    );
    assert_eq!(
        preview_hardware_extra_frames(
            PreviewHardwareDecodeRequest::PreferHardwareDecode,
            HwAccelBackend::Vaapi
        ),
        0
    );
    assert_eq!(
        preview_hardware_extra_frames(PreviewHardwareDecodeRequest::Auto, HwAccelBackend::Vaapi),
        0
    );
}

#[test]
fn safe_cuda_outputs_do_not_reserve_decoder_surface_leases() {
    for request in [
        PreviewHardwareDecodeRequest::Auto,
        PreviewHardwareDecodeRequest::PreferHardwareDecode,
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewHardwareDecodeRequest::RequireGpuResident,
    ] {
        assert_eq!(
            preview_hardware_extra_frames(request, HwAccelBackend::Cuda),
            0
        );
    }
}

#[test]
fn decoded_temporal_extent_is_end_exclusive_and_unknown_is_point_only() {
    let extent = DecodedTemporalExtent::from_duration(1_000, 40);
    assert!(extent.covers(1_000));
    assert!(extent.covers(1_039));
    assert!(!extent.covers(1_040));

    let unknown = DecodedTemporalExtent::point(2_000);
    assert!(unknown.covers(2_000));
    assert!(!unknown.covers(2_001));
    assert!(!temporal_selection_is_approximate(2_000, Some(unknown)));
    assert!(temporal_selection_is_approximate(2_001, Some(unknown)));
    assert!(!temporal_selection_is_approximate(2_001, None));

    let mut unproven_diagnostics =
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba);
    unproven_diagnostics.selected_pts = Some(3_000);
    unproven_diagnostics.selected_duration_pts = Some(40);
    let unproven = DecodedTemporalExtent::from_diagnostics(unproven_diagnostics)
        .expect("selected PTS must retain point evidence");
    assert_eq!(unproven.source, super::PreviewTemporalExtentSource::Unknown);
    assert!(!unproven.covers(3_001));
}

#[test]
fn decoder_temporal_selection_projects_only_complete_bounded_evidence() {
    let mut diagnostics = PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba);
    diagnostics.requested_pts = Some(1_020);
    diagnostics.selected_pts = Some(1_000);
    diagnostics.selected_duration_pts = Some(40);
    diagnostics.selected_temporal_extent_source = super::PreviewTemporalExtentSource::FrameDuration;
    let selection = diagnostics.temporal_selection().expect("complete temporal selection");
    assert_eq!(selection.requested_pts, 1_020);
    assert_eq!(selection.selected_pts, 1_000);
    assert_eq!(selection.selected_duration_pts, 40);
    assert_eq!(
        selection.extent_source,
        super::PreviewTemporalExtentSource::FrameDuration
    );
    assert!(!selection.temporal_approximation);
    let target = |n, d| {
        mondrian_core::SourceSampleTarget::covering(mondrian_core::TimelineTime::new(n, d).unwrap())
    };
    assert!(
        selection.covering_target(target(1, 50)).is_none(),
        "unknown selection clock cannot prove reuse"
    );
    diagnostics.selection_clock = super::PreviewDecodeSelectionClock::new(1, 1000, 1000, 1);
    let duration_only = diagnostics.temporal_selection().unwrap();
    assert!(
        duration_only.covering_target(target(1, 50)).is_none(),
        "declared duration cannot bypass VFR successor confirmation"
    );
    assert_eq!(
        duration_only.covering_target(target(0, 1)).unwrap().requested_pts,
        1000
    );
    let terminal = super::PreviewDecodeTemporalSelection {
        extent_source: super::PreviewTemporalExtentSource::TerminalDuration,
        ..duration_only
    };
    assert_eq!(
        terminal.covering_target(target(1, 50)).unwrap().requested_pts,
        1020
    );
    assert!(terminal.covering_target(target(1, 25)).is_none());
    diagnostics.selected_temporal_extent_source =
        super::PreviewTemporalExtentSource::SuccessorBoundary;
    let selection = diagnostics.temporal_selection().unwrap();
    assert_eq!(
        selection.covering_target(target(1, 50)).unwrap().requested_pts,
        1020
    );
    assert!(
        selection.covering_target(target(1, 25)).is_none(),
        "exclusive end is not covered"
    );
    let reverse_edge = mondrian_core::SourceSampleTarget::strict_predecessor(
        mondrian_core::TimelineTime::new(1, 25).unwrap(),
    );
    assert_eq!(
        selection.covering_target(reverse_edge).unwrap().requested_pts,
        1039
    );
    let mut approximate = selection;
    approximate.temporal_approximation = true;
    assert!(approximate.covering_target(target(1, 50)).is_none());
    let field_clock = super::PreviewDecodeSelectionClock::new(1, 1000, 500, 2).unwrap();
    assert_eq!(field_clock.project(target(1, 100)), Some(1020));
    assert!(super::PreviewDecodeSelectionClock::new(0, 1000, 0, 1).is_none());
    assert!(super::PreviewDecodeSelectionClock::new(1, i64::MAX, 0, 2).is_none());
    assert!(super::PreviewDecodeSelectionClock::new(1, 1000, i64::MAX, 2).is_none());
    assert!(field_clock.project(target(-1, 100)).is_none());

    diagnostics.selected_temporal_extent_source = super::PreviewTemporalExtentSource::Unknown;
    assert!(diagnostics.temporal_selection().is_none());
    diagnostics.selected_temporal_extent_source = super::PreviewTemporalExtentSource::FrameDuration;
    diagnostics.selected_duration_pts = Some(0);
    assert!(diagnostics.temporal_selection().is_none());
    diagnostics.selected_pts = Some(i64::MAX);
    diagnostics.selected_duration_pts = Some(1);
    assert!(diagnostics.temporal_selection().is_none());
    diagnostics.selected_pts = Some(1_000);
    diagnostics.requested_pts = None;
    assert!(diagnostics.temporal_selection().is_none());
}

#[test]
fn real_concat_duration_selects_covering_before_even_when_successor_is_nearer() {
    let before = DecodedTemporalExtent::from_duration(735_560_143, 55_882);
    let after = DecodedTemporalExtent::from_duration(735_616_025, 20_020);

    for requested_pts in [735_574_840, 735_594_860] {
        for access_mode in [
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        ] {
            let selected = select_decoded_temporal_candidate(
                requested_pts,
                access_mode,
                Some(before),
                Some(after),
            )
            .expect("covering temporal candidate");
            assert_eq!(
                selected,
                (
                    DecodedTemporalCandidate::Before,
                    before.with_successor(after.start_pts),
                )
            );
            assert!(!temporal_selection_is_approximate(
                requested_pts,
                Some(selected.1)
            ));
        }
    }
    assert!(
        after.distance_to(735_594_860) < before.distance_to(735_594_860),
        "fixture must prove nearest-PTS selection would choose the wrong future frame"
    );
}

#[test]
fn successor_boundary_proves_unknown_before_extent_without_claiming_a_gap() {
    let before = DecodedTemporalExtent::point(10_000);
    let after = DecodedTemporalExtent::point(10_040);
    let selected = select_decoded_temporal_candidate(
        10_039,
        PreviewDecodeAccessMode::PlaybackCursor,
        Some(before),
        Some(after),
    )
    .expect("successor-proven temporal candidate");

    assert_eq!(selected.0, DecodedTemporalCandidate::Before);
    assert_eq!(selected.1.duration_pts, Some(40));
    assert!(selected.1.covers(10_039));
    assert!(!selected.1.covers(10_040));
}

#[test]
fn successor_boundary_overrides_an_overlapping_declared_duration() {
    let before = DecodedTemporalExtent::from_duration(100, 100);
    let after = DecodedTemporalExtent::from_duration(140, 20);

    let before_selection = select_decoded_temporal_candidate(
        139,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(before),
        Some(after),
    )
    .expect("pre-successor request must select the predecessor");
    assert_eq!(before_selection.0, DecodedTemporalCandidate::Before);
    assert_eq!(before_selection.1.end_pts(), Some(140));

    let after_selection = select_decoded_temporal_candidate(
        150,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(before),
        Some(after),
    )
    .expect("post-successor request must select the successor");
    assert_eq!(after_selection.0, DecodedTemporalCandidate::After);
    assert!(!temporal_selection_is_approximate(
        150,
        Some(after_selection.1)
    ));
}

#[test]
fn successor_boundary_extends_a_short_declared_duration_across_a_vfr_hold() {
    let before = DecodedTemporalExtent::from_duration(80, 10);
    let after = DecodedTemporalExtent::from_duration(100, 10);

    let selected = select_decoded_temporal_candidate(
        90,
        PreviewDecodeAccessMode::PlaybackCursor,
        Some(before),
        Some(after),
    )
    .expect("the predecessor remains presented until the next decoded frame");

    assert_eq!(selected.0, DecodedTemporalCandidate::Before);
    assert_eq!(selected.1.end_pts(), Some(100));
    assert_eq!(
        selected.1.source,
        super::PreviewTemporalExtentSource::SuccessorBoundary
    );
}

#[test]
fn long_successor_proven_vfr_extent_is_not_rejected_by_nominal_distance() {
    let before = DecodedTemporalExtent::point(100);
    let after = DecodedTemporalExtent::point(1_000);
    let selected = select_decoded_temporal_candidate(
        900,
        PreviewDecodeAccessMode::PlaybackCursor,
        Some(before),
        Some(after),
    )
    .expect("successor must prove the long VFR hold");

    assert_eq!(selected.0, DecodedTemporalCandidate::Before);
    assert!(selected.1.covers(900));
    assert!(
        decoded_temporal_candidate_within_selection_distance(selected.1, 900, 80),
        "a proven covering interval must not be constrained by a nominal-frame distance"
    );
}

#[test]
fn positive_frame_duration_is_mode_independent_without_a_successor() {
    let frame_extent = DecodedTemporalExtent::from_duration(100, 100);

    for access_mode in [
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeAccessMode::ScrubCursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    ] {
        let selected =
            select_decoded_temporal_candidate(150, access_mode, Some(frame_extent), None)
                .expect("positive frame duration must cover independently of access policy");

        assert_eq!(selected.0, DecodedTemporalCandidate::Before);
        assert_eq!(selected.1, frame_extent);
        assert!(!temporal_selection_is_approximate(150, Some(selected.1)));
    }
}

#[test]
fn exact_decode_waits_for_a_successor_before_trusting_intermediate_frame_duration() {
    let declared = DecodedTemporalExtent::from_duration(100, 100);
    let successor = DecodedTemporalExtent::from_duration(140, 20);

    for access_mode in [
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    ] {
        assert!(duration_only_selection_is_unconfirmed(
            150,
            access_mode,
            Some(declared),
            None,
        ));
        assert!(!duration_only_selection_is_unconfirmed(
            100,
            access_mode,
            Some(declared),
            None,
        ));
        assert!(!duration_only_selection_is_unconfirmed(
            150,
            access_mode,
            Some(declared),
            Some(successor),
        ));
        assert!(!duration_only_selection_is_unconfirmed(
            150,
            access_mode,
            Some(DecodedTemporalExtent {
                source: super::PreviewTemporalExtentSource::TerminalDuration,
                ..declared
            }),
            None,
        ));
    }
    assert!(!duration_only_selection_is_unconfirmed(
        150,
        PreviewDecodeAccessMode::ScrubCursor,
        Some(declared),
        None,
    ));
}

#[test]
fn successor_boundary_closes_a_short_declared_vfr_gap_for_every_access_mode() {
    let before = DecodedTemporalExtent::from_duration(100, 5);
    let after = DecodedTemporalExtent::from_duration(120, 5);
    let requested_pts = 118;

    for access_mode in [
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeAccessMode::ScrubCursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    ] {
        let selected = select_decoded_temporal_candidate(
            requested_pts,
            access_mode,
            Some(before),
            Some(after),
        )
        .expect("the predecessor remains presented until the decoded successor");
        assert_eq!(selected.0, DecodedTemporalCandidate::Before);
        assert_eq!(selected.1.end_pts(), Some(120));
        assert!(!temporal_selection_is_approximate(
            requested_pts,
            Some(selected.1)
        ));
    }
}

#[test]
fn exact_retained_selection_waits_for_successor_confirmation() {
    let declared = DecodedTemporalExtent::from_duration(80, 40);
    let requested_pts = 83;

    assert!(declared.covers(requested_pts));
    assert!(!retained_selection_is_exact_and_confirmed(
        requested_pts,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(declared),
        None,
    ));

    let successor = DecodedTemporalExtent::from_duration(120, 40);
    assert!(retained_selection_is_exact_and_confirmed(
        requested_pts,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        Some(declared),
        Some(successor),
    ));
}

#[test]
fn exact_access_rejects_an_expired_declared_extent_without_successor_evidence() {
    let before = DecodedTemporalExtent::from_duration(100, 5);
    let requested_pts = 118;

    let scrub = select_decoded_temporal_candidate(
        requested_pts,
        PreviewDecodeAccessMode::ScrubCursor,
        Some(before),
        None,
    )
    .expect("nearest scrub candidate");
    assert_eq!(scrub.0, DecodedTemporalCandidate::Before);
    assert!(temporal_selection_is_approximate(
        requested_pts,
        Some(scrub.1)
    ));

    for access_mode in [
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    ] {
        assert!(
            select_decoded_temporal_candidate(requested_pts, access_mode, Some(before), None)
                .is_none(),
            "exact access still requires a successor or another covering extent"
        );
    }
}

fn test_source_color() -> PreviewSourceColorContract {
    PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited)
}

fn covering_decode_request<'a>(
    path: &'a Path,
    source_time: TimelineTime,
    access_mode: PreviewDecodeAccessMode,
    source_color: PreviewSourceColorContract,
) -> PreviewDecodeRequest<'a> {
    PreviewDecodeRequest::new(
        path,
        SourceSampleTarget::covering(source_time),
        access_mode,
        source_color,
    )
}

fn test_linear_source_color() -> PreviewSourceColorContract {
    PreviewSourceColorContract::automatic(ColorSpace::Aces2065_1, DecodedVideoRange::Full)
}

#[test]
fn authored_yuv_coefficients_are_independent_of_rgb_color_range_and_data() {
    use mondrian_core::timeline_data::{MediaMatrixInterpretation, MediaYuvMatrix};
    let override_matrix = MediaMatrixInterpretation::Override { matrix: MediaYuvMatrix::Smpte170M };
    let source =
        PreviewSourceColorContract::automatic(ColorSpace::Rec2100Pq, DecodedVideoRange::Limited);
    let authored = source.with_matrix_interpretation(override_matrix);
    assert_ne!(
        source, authored,
        "decode/cache identity includes the authored coefficient authority"
    );
    assert_eq!(authored.color_space(), Some(ColorSpace::Rec2100Pq));
    assert_eq!(authored.range, source.range);
    for raw in [
        DecodedVideoMatrix::Unknown,
        DecodedVideoMatrix::Bt709,
        DecodedVideoMatrix::Unsupported,
    ] {
        assert_eq!(
            authored.resolve_yuv_matrix(raw),
            DecodedVideoMatrix::Smpte170M
        );
    }
    assert_eq!(
        authored.with_matrix_interpretation(MediaMatrixInterpretation::Auto),
        source
    );
    let data = PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull);
    assert_eq!(data.with_matrix_interpretation(override_matrix), data);
    let serialized = serde_json::to_string(&authored).expect("contract encoding");
    assert_eq!(
        serde_json::from_str::<PreviewSourceColorContract>(&serialized).expect("contract decoding"),
        authored
    );
}

#[test]
fn data_texture_source_contract_round_trips_and_is_a_distinct_cache_identity() {
    let data = PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull)
        .with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709);
    let color = PreviewSourceColorContract::new(
        ColorSpace::LinearRec2020,
        DecodedVideoRangeContract::OverrideFull,
    );
    let encoded = serde_json::to_string(&data).expect("serialize DataTexture contract");
    let decoded: PreviewSourceColorContract =
        serde_json::from_str(&encoded).expect("deserialize DataTexture contract");

    assert_eq!(decoded, data);
    assert!(decoded.is_data_texture());
    assert_eq!(decoded.color_space(), None);
    assert!(!decoded.is_scene_linear());
    assert_eq!(
        decoded.yuv_matrix_fallback, None,
        "numeric RGB never accepts a YUV color-matrix fallback"
    );
    let identities = std::collections::HashSet::from([data, color]);
    assert_eq!(identities.len(), 2);
}

fn test_rgba_contract() -> DecodedRgbaFrameContract {
    DecodedRgbaFrameContract::source_rgb(
        test_source_color(),
        DecodedVideoMatrix::Bt709,
        DecodedVideoRange::Limited,
    )
}

#[derive(Debug)]
struct TestNativeDecodedFrameResource {
    kind: DecodedGpuFrameHandleKind,
    id: NonZeroU64,
    drops: Option<Arc<AtomicUsize>>,
}

impl PreviewNativeDecodedFrameResource for TestNativeDecodedFrameResource {
    fn handle_kind(&self) -> DecodedGpuFrameHandleKind {
        self.kind
    }

    fn handle_id(&self) -> NonZeroU64 {
        self.id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for TestNativeDecodedFrameResource {
    fn drop(&mut self) {
        if let Some(drops) = &self.drops {
            drops.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn test_native_handle(kind: DecodedGpuFrameHandleKind, id: u64) -> PreviewNativeDecodedFrameHandle {
    PreviewNativeDecodedFrameHandle::new(TestNativeDecodedFrameResource {
        kind,
        id: NonZeroU64::new(id).expect("test native handle id must be non-zero"),
        drops: None,
    })
}

fn synthetic_d3d11_frame(
    software_format: ffmpeg::ffi::AVPixelFormat,
) -> ffmpeg::util::frame::video::Video {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::D3D11);
    frame.set_width(1920);
    frame.set_height(1080);
    frame.set_color_range(ffmpeg::util::color::Range::MPEG);
    // SAFETY: Every AVBufferRef assigned to the synthetic frame is owned by
    // the frame and released by its normal drop. The hardware-context bytes
    // are initialized before being read, and native pointers are never
    // dereferenced by these media contract tests.
    unsafe {
        let raw = frame.as_mut_ptr();
        let surface = ffmpeg::ffi::av_buffer_alloc(1);
        assert!(
            !surface.is_null(),
            "test surface buffer allocation must succeed"
        );
        (*raw).buf[0] = surface;
        (*raw).data[0] = std::ptr::NonNull::<u8>::dangling().as_ptr();
        (*raw).data[1] = 2usize as *mut u8;

        let context =
            ffmpeg::ffi::av_buffer_alloc(std::mem::size_of::<ffmpeg::ffi::AVHWFramesContext>());
        assert!(
            !context.is_null(),
            "test hardware context allocation must succeed"
        );
        std::ptr::write_bytes(
            (*context).data,
            0,
            std::mem::size_of::<ffmpeg::ffi::AVHWFramesContext>(),
        );
        (*((*context).data.cast::<ffmpeg::ffi::AVHWFramesContext>())).sw_format = software_format;
        (*raw).hw_frames_ctx = context;
        (*raw).chroma_location = ffmpeg::util::chroma::Location::Left.into();
    }
    frame
}

#[cfg(mondrian_ffmpeg_7_1)]
fn synthetic_d3d12_frame(
    software_format: ffmpeg::ffi::AVPixelFormat,
) -> ffmpeg::util::frame::video::Video {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::D3D12);
    frame.set_width(3840);
    frame.set_height(2160);
    frame.set_color_range(ffmpeg::util::color::Range::MPEG);
    // SAFETY: Both AVBufferRefs are owned by the frame. data[0] points into
    // buf[0], so cloning the AVFrame also retains the synthetic descriptor.
    // The fake COM pointers are only checked for non-null and never called.
    unsafe {
        let raw = frame.as_mut_ptr();
        let descriptor = ffmpeg::ffi::av_buffer_alloc(std::mem::size_of::<AvD3D12VaFrame>());
        assert!(
            !descriptor.is_null(),
            "test D3D12 descriptor allocation must succeed"
        );
        let native = (*descriptor).data.cast::<AvD3D12VaFrame>();
        native.write(AvD3D12VaFrame {
            texture: std::ptr::NonNull::<u8>::dangling().as_ptr().cast::<c_void>(),
            #[cfg(mondrian_ffmpeg_d3d12va_frame_v2)]
            subresource_index: 0,
            sync_ctx: AvD3D12VaSyncContext {
                fence: std::ptr::NonNull::<u16>::dangling().as_ptr().cast::<c_void>(),
                event: std::ptr::null_mut(),
                fence_value: 9,
            },
            #[cfg(mondrian_ffmpeg_d3d12va_frame_v2)]
            flags: 0,
        });
        (*raw).buf[0] = descriptor;
        (*raw).data[0] = native.cast::<u8>();

        let context =
            ffmpeg::ffi::av_buffer_alloc(std::mem::size_of::<ffmpeg::ffi::AVHWFramesContext>());
        assert!(
            !context.is_null(),
            "test hardware context allocation must succeed"
        );
        std::ptr::write_bytes(
            (*context).data,
            0,
            std::mem::size_of::<ffmpeg::ffi::AVHWFramesContext>(),
        );
        (*((*context).data.cast::<ffmpeg::ffi::AVHWFramesContext>())).sw_format = software_format;
        (*raw).hw_frames_ctx = context;
        (*raw).chroma_location = ffmpeg::util::chroma::Location::Left.into();
    }
    frame
}

#[test]
fn preview_decode_backend_defaults_to_auto_without_a_process_global_setter() {
    assert_eq!(super::preview_decode_backend(), PreviewDecodeBackend::Auto);
}

#[test]
fn external_ffmpeg_cpu_rgba_policy_is_still_frame_only() {
    assert!(!preview_external_ffmpeg_cpu_rgba_allowed_for_access_mode(
        PreviewDecodeAccessMode::PlaybackCursor
    ));
    assert!(!preview_external_ffmpeg_cpu_rgba_allowed_for_access_mode(
        PreviewDecodeAccessMode::ScrubCursor
    ));
    assert!(preview_external_ffmpeg_cpu_rgba_allowed_for_access_mode(
        PreviewDecodeAccessMode::RandomAccessStillFrame
    ));
}

#[test]
fn preview_decode_request_defaults_to_auto_hardware_decode() {
    let request = PreviewDecodeRequest::new(
        Path::new("clip.mov"),
        SourceSampleTarget::covering(TimelineTime::ZERO),
        PreviewDecodeAccessMode::PlaybackCursor,
        test_source_color(),
    );

    assert_eq!(
        request.hardware_decode_request,
        PreviewHardwareDecodeRequest::Auto
    );
    assert_eq!(
        request
            .with_hardware_decode_request(PreviewHardwareDecodeRequest::PreferHardwareDecode)
            .hardware_decode_request,
        PreviewHardwareDecodeRequest::PreferHardwareDecode
    );
    assert_eq!(
        request
            .with_hardware_decode_request(PreviewHardwareDecodeRequest::PreferGpuResident)
            .hardware_decode_request,
        PreviewHardwareDecodeRequest::PreferGpuResident
    );
}

#[test]
fn exact_source_sample_lowers_to_stream_pts_with_start_offset() {
    assert_eq!(
        super::source_sample_to_stream_pts(
            SourceSampleTarget::covering(TimelineTime::new(1, 3).expect("exact source time")),
            ffmpeg::Rational(1, 90_000),
            9_000,
        )
        .expect("valid stream target"),
        39_000
    );
}

#[test]
fn source_sample_boundary_controls_half_open_grid_lowering() {
    assert_eq!(
        super::source_sample_to_stream_pts(
            SourceSampleTarget::covering(TimelineTime::new(1, 2).expect("exact source time")),
            ffmpeg::Rational(1, 1),
            0,
        )
        .expect("valid stream target"),
        0
    );
    assert_eq!(
        super::source_sample_to_stream_pts(
            SourceSampleTarget::strict_predecessor(
                TimelineTime::new(1, 1).expect("exact source boundary"),
            ),
            ffmpeg::Rational(1, 1),
            0,
        )
        .expect("valid strict-predecessor target"),
        0
    );
}

#[test]
fn field_rate_selection_keeps_half_picture_times_distinct_on_coarse_stream_grid() {
    let second_field =
        SourceSampleTarget::covering(TimelineTime::new(1, 50).expect("exact second-field time"));
    assert_eq!(
        super::source_sample_to_stream_pts(second_field, ffmpeg::Rational(1, 25), 0)
            .expect("coarse demux target"),
        0
    );
    assert_eq!(
        super::source_sample_to_selection_pts(second_field, ffmpeg::Rational(1, 25), 0, 2)
            .expect("exact field-rate target"),
        1
    );
    assert_eq!(
        super::source_sample_to_selection_pts(
            SourceSampleTarget::covering(
                TimelineTime::new(1, 25).expect("exact next-picture time")
            ),
            ffmpeg::Rational(1, 25),
            0,
            2,
        )
        .expect("exact next-picture target"),
        2
    );
}

#[test]
fn exact_source_time_preserves_long_duration_without_float_drift() {
    assert_eq!(
        super::source_sample_to_stream_pts(
            SourceSampleTarget::covering(
                TimelineTime::new(360_000, 1).expect("exact source time"),
            ),
            ffmpeg::Rational(1, 90_000),
            0,
        )
        .expect("valid stream target"),
        32_400_000_000
    );
}

#[test]
fn exact_source_time_rejects_negative_targets_and_invalid_time_bases() {
    assert!(super::source_sample_to_stream_pts(
        SourceSampleTarget::covering(TimelineTime::new(-1, 1).expect("exact source time")),
        ffmpeg::Rational(1, 90_000),
        0,
    )
    .is_err());
    assert!(super::source_sample_to_stream_pts(
        SourceSampleTarget::covering(TimelineTime::ZERO),
        ffmpeg::Rational(0, 1),
        0,
    )
    .is_err());
}

#[test]
fn external_ffmpeg_argument_is_lowered_only_at_the_cli_adapter() {
    assert_eq!(
        super::ffmpeg_source_time_arg(
            SourceSampleTarget::covering(TimelineTime::new(5, 4).expect("exact source time")),
            ffmpeg::Rational(1, 100),
        )
        .expect("valid CLI target"),
        "1.250000"
    );
}

#[test]
fn hardware_decode_plan_does_not_report_native_before_frame_is_observed() {
    let plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );

    assert_eq!(
        plan.request,
        PreviewHardwareDecodeRequest::PreferGpuResident
    );
    assert_ne!(
        plan.decision,
        PreviewHardwareDecodeDecision::GpuResidentNative
    );
    assert_eq!(plan.probe.frame_residency, DecodedFrameResidency::CpuRgba);
    assert!(!plan.probe.native_decoder_active);
    assert!(!plan.probe.zero_copy_active);
    let expected_adapter_available = match plan.ffmpeg_codec_config.hw_pixel_format {
        Some(
            crate::decoder::HwAccelPixelFormat::D3D12 | crate::decoder::HwAccelPixelFormat::D3D11,
        ) => {
            cfg!(target_os = "windows")
        }
        Some(crate::decoder::HwAccelPixelFormat::VideoToolbox) => cfg!(target_os = "macos"),
        Some(
            crate::decoder::HwAccelPixelFormat::Vaapi | crate::decoder::HwAccelPixelFormat::Cuda,
        ) => cfg!(target_os = "linux"),
        _ => false,
    };
    assert_eq!(
        plan.probe.decoder_adapter_available,
        expected_adapter_available
    );
}

#[test]
fn hardware_decode_plan_rejects_h264_high422_before_device_setup() {
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );

    plan.apply_stream_profile(ffmpeg::codec::Profile::H264(
        ffmpeg::codec::profile::H264::High422,
    ));

    assert_eq!(
        plan.decision,
        PreviewHardwareDecodeDecision::CpuRgbaCodecUnsupported
    );
    assert!(!plan.ffmpeg_codec_config.ffmpeg_codec_config_available);
    assert!(!plan.should_configure_hardware_decoder(PreviewDecodeAccessMode::PlaybackCursor));
    assert!(plan.probe.reason.contains("High422"));
}

#[test]
fn hardware_decode_plan_can_prefer_cpu_transfer_without_requiring_native_residency() {
    let plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferHardwareDecode,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );

    assert_eq!(
        plan.request,
        PreviewHardwareDecodeRequest::PreferHardwareDecode
    );
    if plan.ffmpeg_codec_config.ffmpeg_codec_config_available {
        assert!(!plan.ffmpeg_device_context.device_create_attempted);
        assert!(!plan.ffmpeg_device_context.device_context_created);
        assert!(plan.ffmpeg_device_context.reason.contains("owning decode Session"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn hardware_decode_plan_reason_tracks_the_renderer_selected_cuda_backend() {
    let plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        Some(crate::HwAccelDeviceSelector::CudaDeviceOrdinal(0)),
    );

    assert_eq!(plan.probe.candidate_backend, Some(HwAccelBackend::Cuda));
    assert!(
        plan.probe.reason.contains(HwAccelBackend::Cuda.as_str()),
        "selected CUDA plan reported an unrelated backend: {}",
        plan.probe.reason
    );
    assert!(!plan.probe.reason.contains("VA-API"));
}

#[test]
fn hardware_decode_plan_configures_required_gpu_without_cpu_transfer_fallback() {
    let plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::RequireGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );

    assert_eq!(
        plan.request,
        PreviewHardwareDecodeRequest::RequireGpuResident
    );
    assert!(!plan.allows_cpu_transfer_fallback());
    if plan.ffmpeg_codec_config.ffmpeg_codec_config_available {
        assert!(!plan.ffmpeg_device_context.device_create_attempted);
        assert!(!plan.ffmpeg_device_context.device_context_created);
        assert!(plan.ffmpeg_device_context.reason.contains("owning decode Session"));
    }
}

#[test]
fn hardware_decode_plan_supports_interactive_access_modes() {
    for access_mode in [
        PreviewDecodeAccessMode::ScrubCursor,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    ] {
        assert!(PreviewHardwareDecodePlan::plan_requires_device_context(
            PreviewHardwareDecodeRequest::PreferGpuResident,
            access_mode,
            PreviewDecodeBackend::Auto,
        ));
    }
}

#[test]
fn hardware_decode_plan_advances_to_the_next_static_candidate_after_session_failure() {
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferHardwareDecode,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );
    let first = plan.probe.candidate_backend;
    plan.mark_device_context_setup_failed(crate::decoder::HwAccelDeviceContextProbe::deferred(
        first.unwrap_or(HwAccelBackend::None),
        true,
        "test first-backend failure",
    ));

    if plan.advance_hardware_candidate(
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
    ) {
        assert_ne!(plan.probe.candidate_backend, first);
        assert_eq!(
            plan.hardware_cpu_transfer_status,
            PreviewHardwareDecodeCpuTransferStatus::NotAttempted
        );
    }
}

#[test]
fn hardware_decode_plan_marks_external_cpu_rgba_backend_boundary() {
    let plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::ExternalFfmpegCpuRgba,
        ffmpeg::codec::Id::H264,
        None,
    );

    assert_eq!(
        plan.decision,
        PreviewHardwareDecodeDecision::CpuRgbaBackendBoundary
    );
}

#[test]
fn hardware_decode_cpu_transfer_is_active_but_not_gpu_resident() {
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );

    plan.mark_hardware_cpu_transfer_configured(HwAccelBackend::D3D11VA);
    assert!(plan.hardware_cpu_transfer_configured);
    assert!(!plan.hardware_cpu_transfer_observed);
    assert_eq!(
        plan.hardware_cpu_transfer_status,
        PreviewHardwareDecodeCpuTransferStatus::ConfiguredAwaitingFrame
    );
    assert!(!plan.probe.native_decoder_active);
    assert!(!plan.probe.zero_copy_active);
    assert_eq!(plan.probe.frame_residency, DecodedFrameResidency::CpuRgba);
    assert_eq!(
        PreviewHardwareDecodeBlocker::from_probe(&plan.probe),
        PreviewHardwareDecodeBlocker::TextureResidencyNotConnected
    );

    plan.mark_hardware_cpu_transfer_observed();
    assert!(plan.hardware_cpu_transfer_observed);
    assert_eq!(
        plan.hardware_cpu_transfer_status,
        PreviewHardwareDecodeCpuTransferStatus::Observed
    );
    assert_eq!(
        plan.decision,
        PreviewHardwareDecodeDecision::HardwareDecodeCpuTransfer
    );
    assert_eq!(
        plan.probe.selected_backend,
        plan.probe.candidate_backend.unwrap_or(HwAccelBackend::None)
    );
    assert!(plan.probe.native_decoder_active);
    assert!(!plan.probe.zero_copy_active);
}

#[test]
fn hardware_decode_cpu_transfer_setup_states_are_structured() {
    let mut setup_failed = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );
    setup_failed.mark_hardware_cpu_transfer_setup_failed();
    assert_eq!(
        setup_failed.hardware_cpu_transfer_status,
        PreviewHardwareDecodeCpuTransferStatus::SetupFailed
    );
    assert!(!setup_failed.hardware_cpu_transfer_configured);
    assert!(!setup_failed.hardware_cpu_transfer_observed);

    let mut open_failed = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );
    open_failed.mark_hardware_cpu_transfer_configured(HwAccelBackend::D3D11VA);
    open_failed.mark_hardware_cpu_transfer_decoder_open_failed();
    assert_eq!(
        open_failed.hardware_cpu_transfer_status,
        PreviewHardwareDecodeCpuTransferStatus::DecoderOpenFailed
    );
    assert!(open_failed.hardware_cpu_transfer_configured);
    assert!(!open_failed.hardware_cpu_transfer_observed);
}

#[test]
fn preview_decode_threading_kind_names_and_env_values_are_stable() {
    assert_eq!(PreviewDecodeThreadingKind::None.as_str(), "None");
    assert_eq!(PreviewDecodeThreadingKind::Frame.as_str(), "Frame");
    assert_eq!(PreviewDecodeThreadingKind::Slice.as_str(), "Slice");
    assert_eq!(
        PreviewDecodeThreadingKind::default(),
        PreviewDecodeThreadingKind::Frame
    );
    assert_eq!(
        PreviewDecodeThreadingKind::from_env("off"),
        Some(PreviewDecodeThreadingKind::None)
    );
    assert_eq!(
        PreviewDecodeThreadingKind::from_env("frame"),
        Some(PreviewDecodeThreadingKind::Frame)
    );
    assert_eq!(
        PreviewDecodeThreadingKind::from_env("slice"),
        Some(PreviewDecodeThreadingKind::Slice)
    );
    assert_eq!(PreviewDecodeThreadingKind::from_env("surprise"), None);
}

#[test]
fn exr_decode_policy_disables_frame_thread_shutdown_deadlock() {
    let requested =
        PreviewDecodeThreadingConfig { kind: PreviewDecodeThreadingKind::Frame, count: 8 };
    assert_eq!(
        apply_preview_codec_threading_policy(ffmpeg::codec::Id::EXR, requested),
        PreviewDecodeThreadingConfig { kind: PreviewDecodeThreadingKind::None, count: 1 }
    );
    assert_eq!(
        apply_preview_codec_threading_policy(ffmpeg::codec::Id::H264, requested),
        requested
    );
}

#[test]
fn d3d12_hevc_seek_has_no_frame_pipeline_across_supersession() {
    use super::{
        preview_decode_threading_config, preview_decode_threading_config_for_codec, HwAccelBackend,
    };
    use ffmpeg::codec::Id;
    use PreviewDecodeAccessMode::{PlaybackCursor, RandomAccessStillFrame, ScrubCursor};

    for mode in [ScrubCursor, RandomAccessStillFrame] {
        assert_eq!(
            preview_decode_threading_config_for_codec(
                Id::HEVC,
                HwAccelBackend::D3D12VA,
                mode,
                Some(8)
            ),
            PreviewDecodeThreadingConfig { kind: PreviewDecodeThreadingKind::None, count: 1 },
        );
    }
    for (codec, backend, mode) in [
        (Id::HEVC, HwAccelBackend::D3D12VA, PlaybackCursor),
        (Id::H264, HwAccelBackend::D3D12VA, RandomAccessStillFrame),
        (Id::HEVC, HwAccelBackend::None, RandomAccessStillFrame),
        (Id::HEVC, HwAccelBackend::Cuda, ScrubCursor),
        (Id::HEVC, HwAccelBackend::VideoToolbox, ScrubCursor),
    ] {
        assert_eq!(
            preview_decode_threading_config_for_codec(codec, backend, mode, None),
            preview_decode_threading_config(codec, backend, mode),
        );
    }
}

#[test]
fn decoder_threading_policy_preserves_software_fallback_and_other_backends() {
    use super::{default_decoder_threading_kind, HwAccelBackend, PreviewDecodeThreadingKind};
    for codec in [ffmpeg::codec::Id::H264, ffmpeg::codec::Id::HEVC] {
        for backend in [
            HwAccelBackend::None,
            HwAccelBackend::Cuda,
            HwAccelBackend::D3D12VA,
            HwAccelBackend::D3D11VA,
            HwAccelBackend::Dxva2,
            HwAccelBackend::Vaapi,
            HwAccelBackend::Vdpau,
        ] {
            assert_eq!(
                default_decoder_threading_kind(codec, backend),
                PreviewDecodeThreadingKind::Frame,
                "{codec:?} fallback/other backend {backend:?} must retain its pipeline"
            );
        }
        assert_eq!(
            default_decoder_threading_kind(codec, HwAccelBackend::VideoToolbox),
            PreviewDecodeThreadingKind::Slice
        );
    }
}

#[test]
fn preview_decode_cpu_budget_coordinates_workers_and_decoder_threads() {
    let small = super::PreviewDecodeCpuBudget::for_available_parallelism(4);
    assert_eq!(small.preview_worker_count, 1);
    assert_eq!(small.decoder_threads_per_worker, 3);
    assert_eq!(small.reserved_interactive_threads, 1);

    let common = super::PreviewDecodeCpuBudget::for_available_parallelism(8);
    assert_eq!(common.preview_worker_count, 2);
    assert_eq!(common.decoder_threads_per_worker, 3);
    assert_eq!(common.max_decoder_threads_per_worker, 6);
    assert_eq!(common.reserved_interactive_threads, 2);

    let large = super::PreviewDecodeCpuBudget::for_available_parallelism(24);
    assert_eq!(large.preview_worker_count, 3);
    assert_eq!(large.decoder_threads_per_worker, 7);
    assert_eq!(large.max_decoder_threads_per_worker, 12);
    assert_eq!(large.reserved_interactive_threads, 2);

    let workstation = super::PreviewDecodeCpuBudget::for_available_parallelism(32);
    assert_eq!(workstation.preview_worker_count, 3);
    assert_eq!(workstation.decoder_threads_per_worker, 10);
    assert_eq!(workstation.max_decoder_threads_per_worker, 12);

    assert_eq!(
        default_decoder_threads_for_access_mode(
            workstation,
            PreviewDecodeAccessMode::PlaybackCursor,
        ),
        12
    );
    assert_eq!(
        default_decoder_threads_for_access_mode(
            workstation,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        ),
        10
    );
}

#[test]
fn worker_thread_limit_caps_playback_failover_without_changing_threading_kind() {
    let requested =
        PreviewDecodeThreadingConfig { kind: PreviewDecodeThreadingKind::Slice, count: 10 };
    assert_eq!(
        super::cap_preview_decode_threading_config(requested, Some(3)),
        PreviewDecodeThreadingConfig { kind: PreviewDecodeThreadingKind::Slice, count: 3 }
    );
    assert_eq!(
        super::cap_preview_decode_threading_config(requested, None),
        requested
    );
    assert_eq!(
        super::cap_preview_decode_threading_config(requested, Some(0)).count,
        1
    );
}

#[test]
fn preview_decode_access_mode_names_and_defaults_are_stable() {
    assert_eq!(
        PreviewDecodeAccessMode::PlaybackCursor.as_str(),
        "PlaybackCursor"
    );
    assert_eq!(PreviewDecodeAccessMode::ScrubCursor.as_str(), "ScrubCursor");
    assert_eq!(
        PreviewDecodeAccessMode::RandomAccessStillFrame.as_str(),
        "RandomAccessStillFrame"
    );
    assert_eq!(
        PreviewDecodeSeekStrategy::KeyframeBefore.as_str(),
        "KeyframeBefore"
    );
    assert_eq!(
        PreviewDecodeSeekStrategy::BoundedKeyframe.as_str(),
        "BoundedKeyframe"
    );
}

#[test]
fn preview_decode_rgba_request_preserves_explicit_contract_fields() {
    let path = PathBuf::from("E:/media/source.mov");
    let fingerprint = synthetic_file_fingerprint(10, 20, 30);
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::new(5, 4).expect("exact source time"),
        PreviewDecodeAccessMode::ScrubCursor,
        test_source_color(),
    )
    .with_max_size(Some(640), Some(360))
    .with_fingerprint(fingerprint)
    .with_adaptive_hints(PreviewDecodeAdaptiveHints {
        scrub_class: PreviewScrubAdaptiveClass::HotRegion,
        ..PreviewDecodeAdaptiveHints::default()
    });

    assert_eq!(request.path, path.as_path());
    assert_eq!(
        request.source_sample.time(),
        TimelineTime::new(5, 4).expect("exact source time")
    );
    assert_eq!(request.max_width, Some(640));
    assert_eq!(request.max_height, Some(360));
    assert_eq!(request.access_mode, PreviewDecodeAccessMode::ScrubCursor);
    assert_eq!(request.fingerprint, Some(fingerprint));
    assert_eq!(
        request.adaptive_hints.scrub_class,
        PreviewScrubAdaptiveClass::HotRegion
    );
}

#[test]
fn preview_decode_access_mode_policies_are_distinct() {
    let playback =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::PlaybackCursor);
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);
    let still =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame);

    assert_eq!(
        playback.forward_reuse_frame_window,
        PREVIEW_PLAYBACK_FORWARD_REUSE_FRAMES
    );
    assert_eq!(
        playback.forward_decode_budget_frames,
        PREVIEW_EXACT_FORWARD_DECODE_BUDGET_FRAMES
    );
    assert!(playback.use_playback_ring);
    assert_eq!(
        playback.seek_strategy,
        PreviewDecodeSeekStrategy::KeyframeBefore
    );

    assert_eq!(
        scrub.forward_reuse_frame_window,
        PREVIEW_SCRUB_FORWARD_REUSE_FRAMES
    );
    assert_eq!(
        scrub.forward_decode_budget_frames,
        PREVIEW_SCRUB_FORWARD_DECODE_BUDGET_FRAMES
    );
    assert!(scrub.forward_decode_budget_frames < playback.forward_decode_budget_frames);
    assert!(!scrub.use_playback_ring);
    assert_eq!(
        scrub.seek_strategy,
        PreviewDecodeSeekStrategy::BoundedKeyframe
    );

    assert_eq!(still.forward_reuse_frame_window, 0);
    assert_eq!(
        still.forward_decode_budget_frames,
        PREVIEW_EXACT_FORWARD_DECODE_BUDGET_FRAMES
    );
    assert!(!still.use_playback_ring);
    assert_eq!(
        still.seek_strategy,
        PreviewDecodeSeekStrategy::KeyframeBefore
    );
}

#[test]
fn exact_still_seek_discards_only_the_distant_non_reference_prefix() {
    let still =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame);
    let playback =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::PlaybackCursor);
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);

    assert_eq!(
        exact_seek_non_reference_discard_until_pts(still, 10_000, 40),
        Some(7_440)
    );
    assert_eq!(
        exact_seek_non_reference_discard_until_pts(playback, 10_000, 40),
        None
    );
    assert_eq!(
        exact_seek_non_reference_discard_until_pts(scrub, 10_000, 40),
        None
    );
}

#[test]
fn forward_decode_budget_counts_packets_whose_output_was_discarded() {
    assert_eq!(forward_decode_work_units(48, 400), 400);
    assert_eq!(forward_decode_work_units(400, 48), 400);
}

#[test]
fn preview_decode_access_policy_budget_exhaustion_is_inclusive() {
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);

    assert!(!scrub
        .forward_decode_budget_exhausted(scrub.forward_decode_budget_frames.saturating_sub(1)));
    assert!(scrub.forward_decode_budget_exhausted(scrub.forward_decode_budget_frames));
    assert!(scrub.forward_decode_budget_exhausted(scrub.forward_decode_budget_frames + 1));
}

#[test]
fn preview_decode_access_policy_adapts_scrub_budget_from_seek_index() {
    let frame_duration_pts = 10;
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);
    let playback =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::PlaybackCursor);
    let probe_index = PreviewSeekIndex::from_probe_keyframes(vec![0, 300, 600]);

    let close_scrub = scrub.adapt_for_request(
        &probe_index,
        40,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints::default(),
    );
    assert_eq!(
        close_scrub.forward_decode_budget_frames,
        PREVIEW_SCRUB_UNINDEXED_FORWARD_DECODE_BUDGET_FRAMES
    );

    let near_next_keyframe_scrub = scrub.adapt_for_request(
        &probe_index,
        290,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints::default(),
    );
    assert_eq!(
        near_next_keyframe_scrub.forward_decode_budget_frames,
        PREVIEW_SCRUB_UNINDEXED_FORWARD_DECODE_BUDGET_FRAMES
    );

    let unindexed_scrub = scrub.adapt_for_request(
        &PreviewSeekIndex::default(),
        290,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints::default(),
    );
    assert_eq!(
        unindexed_scrub.forward_decode_budget_frames,
        PREVIEW_SCRUB_UNINDEXED_FORWARD_DECODE_BUDGET_FRAMES
    );

    let playback_after_adapt = playback.adapt_for_request(
        &probe_index,
        290,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints::default(),
    );
    assert_eq!(
        playback_after_adapt.forward_decode_budget_frames,
        playback.forward_decode_budget_frames
    );
}

#[test]
fn scrub_policy_applies_adaptive_latency_hints() {
    let frame_duration_pts = 1;
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);
    let probe_index = PreviewSeekIndex::from_probe_keyframes(vec![0, 240]);

    let slow = scrub.adapt_for_request(
        &probe_index,
        120,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints {
            scrub_class: PreviewScrubAdaptiveClass::SlowLatency,
            ..PreviewDecodeAdaptiveHints::default()
        },
    );
    assert_eq!(
        slow.scrub_adaptive_class,
        PreviewScrubAdaptiveClass::SlowLatency
    );
    assert_eq!(
        slow.seek_strategy,
        PreviewDecodeSeekStrategy::BoundedKeyframe
    );
    assert!(slow.forward_decode_budget_frames > 0);

    let hot = scrub.adapt_for_request(
        &probe_index,
        120,
        frame_duration_pts,
        PreviewDecodeAdaptiveHints {
            scrub_class: PreviewScrubAdaptiveClass::HotRegion,
            ..PreviewDecodeAdaptiveHints::default()
        },
    );
    assert_eq!(
        hot.scrub_adaptive_class,
        PreviewScrubAdaptiveClass::HotRegion
    );
    assert!(hot.forward_decode_budget_frames <= PREVIEW_SCRUB_HOT_FORWARD_DECODE_BUDGET_FRAMES);
}

#[test]
fn preview_decode_access_policy_forward_reuse_is_mode_specific() {
    let playback =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::PlaybackCursor);
    let scrub = PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);
    let still =
        PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame);
    let frame_duration = 100;
    let last_pts = 1_000;

    assert!(playback.can_continue_forward(
        last_pts,
        last_pts + frame_duration * PREVIEW_PLAYBACK_FORWARD_REUSE_FRAMES,
        frame_duration,
        false
    ));
    assert!(!playback.can_continue_forward(
        last_pts,
        last_pts + frame_duration * (PREVIEW_PLAYBACK_FORWARD_REUSE_FRAMES + 1),
        frame_duration,
        false
    ));
    assert!(scrub.can_continue_forward(
        last_pts,
        last_pts + frame_duration * PREVIEW_SCRUB_FORWARD_REUSE_FRAMES,
        frame_duration,
        false
    ));
    assert!(!scrub.can_continue_forward(
        last_pts,
        last_pts + frame_duration * (PREVIEW_SCRUB_FORWARD_REUSE_FRAMES + 1),
        frame_duration,
        false
    ));
    assert!(
        !playback.can_continue_forward(last_pts, last_pts, frame_duration, false),
        "an exact target equal to the decoder cursor requires retained-frame reuse or a fresh seek"
    );
    assert!(!still.can_continue_forward(last_pts, last_pts, frame_duration, false));
    assert!(!playback.can_continue_forward(
        last_pts,
        last_pts - frame_duration,
        frame_duration,
        false
    ));
    assert!(!playback.can_continue_forward(
        last_pts,
        last_pts + frame_duration,
        frame_duration,
        true
    ));
}

#[test]
fn preview_seek_index_records_distinct_keyframe_packets() {
    let mut index = PreviewSeekIndex::default();

    index.observe_packet(&test_packet(Some(200), None, true));
    index.observe_packet(&test_packet(Some(100), None, true));
    index.observe_packet(&test_packet(Some(200), None, true));
    index.observe_packet(&test_packet(Some(150), None, false));
    index.observe_packet(&test_packet(None, Some(50), true));

    assert_eq!(index.keyframe_at_or_before(49), None);
    assert_eq!(index.keyframe_at_or_before(50), Some(50));
    assert_eq!(index.keyframe_at_or_before(199), Some(100));
    assert_eq!(index.keyframe_at_or_before(200), Some(200));
    assert_eq!(index.keyframe_at_or_before(1_000), Some(200));
    assert_eq!(index.adjacent_keyframe_radius(50), Some(50));
    assert_eq!(index.adjacent_keyframe_radius(100), Some(100));
    assert_eq!(index.adjacent_keyframe_radius(150), Some(50));
    assert_eq!(index.adjacent_keyframe_radius(200), Some(100));
    assert_eq!(
        index.diagnostics(),
        PreviewSeekIndexDiagnostics {
            available: true,
            keyframes: 3,
            observed_packets: 5,
            source: PreviewSeekIndexSource::SessionObserved,
        }
    );
}

#[test]
fn preview_seek_index_uses_decode_timestamp_for_reordered_keyframe_anchor() {
    let mut index = PreviewSeekIndex::from_probe_keyframes(vec![-41]);

    index.observe_packet(&test_packet(Some(10), Some(-41), true));

    assert_eq!(index.keyframe_at_or_before(10), Some(-41));
    assert_eq!(index.keyframe_after(-41), None);
    assert_eq!(index.diagnostics().keyframes, 1);
}

#[test]
fn preview_seek_index_can_be_seeded_from_probe_keyframes() {
    let index = PreviewSeekIndex::from_probe_keyframes(vec![200, 100, 200]);

    assert_eq!(index.keyframe_at_or_before(99), None);
    assert_eq!(index.keyframe_at_or_before(100), Some(100));
    assert_eq!(index.keyframe_at_or_before(150), Some(100));
    assert_eq!(index.keyframe_at_or_before(200), Some(200));
    assert_eq!(
        index.diagnostics(),
        PreviewSeekIndexDiagnostics {
            available: true,
            keyframes: 2,
            observed_packets: 0,
            source: PreviewSeekIndexSource::ProbeBacked,
        }
    );
}

#[test]
fn preview_seek_index_cache_is_keyed_by_path_fingerprint_and_stream() {
    let path = Path::new("cache-keyed-video.mov");
    let fingerprint = synthetic_file_fingerprint(10, 20, 30);
    let cache = PreviewSeekIndexCache::default();

    cache.put(path, fingerprint, 1, &[300, 100, 300]);

    assert!(cache.get(path, fingerprint, 0).is_none());
    assert!(cache.get(Path::new("other-video.mov"), fingerprint, 1).is_none());

    let index = cache
        .get(path, fingerprint, 1)
        .expect("probe-backed seek index should round-trip through cache");
    assert_eq!(index.keyframe_at_or_before(250), Some(100));
    assert_eq!(index.keyframe_at_or_before(400), Some(300));
    assert_eq!(
        index.diagnostics(),
        PreviewSeekIndexDiagnostics {
            available: true,
            keyframes: 2,
            observed_packets: 0,
            source: PreviewSeekIndexSource::ProbeBacked,
        }
    );
}

#[test]
fn preview_seek_index_cache_trims_online_by_lru_entry_and_anchor_budgets() {
    let first_path = Path::new("first.mov");
    let second_path = Path::new("second.mov");
    let first_fingerprint = synthetic_file_fingerprint(11, 21, 31);
    let second_fingerprint = synthetic_file_fingerprint(12, 22, 32);
    let cache =
        PreviewSeekIndexCache::new(PreviewSeekIndexCachePolicy::new(4, usize::MAX, usize::MAX));

    cache.put(first_path, first_fingerprint, 0, &[10, 20]);
    cache.put(second_path, second_fingerprint, 0, &[30, 40]);
    assert!(cache.get(first_path, first_fingerprint, 0).is_some());

    let initial_revision = cache.diagnostics().policy_revision;
    let trimmed_policy = PreviewSeekIndexCachePolicy::new(1, usize::MAX, usize::MAX);
    cache.reconfigure(trimmed_policy);
    assert_eq!(cache.diagnostics().entries, 1);
    assert!(cache.get(first_path, first_fingerprint, 0).is_some());
    assert!(cache.get(second_path, second_fingerprint, 0).is_none());
    assert_eq!(cache.diagnostics().policy_revision, initial_revision + 1);

    cache.reconfigure(trimmed_policy);
    assert_eq!(cache.diagnostics().policy_revision, initial_revision + 1);

    let anchor_bounded =
        PreviewSeekIndexCache::new(PreviewSeekIndexCachePolicy::new(4, 3, usize::MAX));
    anchor_bounded.put(first_path, first_fingerprint, 0, &[10, 20]);
    anchor_bounded.put(second_path, second_fingerprint, 0, &[30, 40]);
    let diagnostics = anchor_bounded.diagnostics();
    assert_eq!(diagnostics.entries, 1);
    assert_eq!(diagnostics.retained_anchors, 2);
    assert_eq!(diagnostics.evictions, 1);
}

#[test]
fn preview_seek_index_cache_rejects_oversize_entries_and_shares_one_owner() {
    let path = Path::new("shared.mov");
    let fingerprint = synthetic_file_fingerprint(13, 23, 33);
    let cache = PreviewSeekIndexCache::default();
    let shared = cache.clone();

    cache.put(path, fingerprint, 0, &[10]);
    assert!(shared.get(path, fingerprint, 0).is_some());
    assert_eq!(cache.diagnostics().hits, 1);

    let byte_bounded = PreviewSeekIndexCache::new(PreviewSeekIndexCachePolicy::new(4, 4, 1));
    byte_bounded.put(path, fingerprint, 0, &[10]);
    assert!(byte_bounded.get(path, fingerprint, 0).is_none());
    let diagnostics = byte_bounded.diagnostics();
    assert_eq!(diagnostics.entries, 0);
    assert_eq!(diagnostics.rejected_entries, 1);
}

#[test]
fn rgba_frame_diagnostics_record_seek_index_evidence() {
    let frame = RgbaFrame::new(
        1,
        1,
        vec![0; 4],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    )
    .with_access_mode(PreviewDecodeAccessMode::ScrubCursor)
    .with_seek_index_diagnostics(
        PreviewSeekIndexDiagnostics {
            available: true,
            keyframes: 4,
            observed_packets: 12,
            source: PreviewSeekIndexSource::ProbeBacked,
        },
        PreviewSeekResolution {
            used_index: true,
            anchor_pts: Some(240),
            probe_work_units: 0,
            origin_restart_seek_error: None,
        },
    );

    assert!(frame.diagnostics.seek_index_available);
    assert_eq!(
        frame.diagnostics.access_mode,
        PreviewDecodeAccessMode::ScrubCursor
    );
    assert_eq!(
        frame.diagnostics.seek_strategy,
        PreviewDecodeSeekStrategy::BoundedKeyframe
    );
    assert_eq!(
        frame.diagnostics.forward_reuse_frame_window,
        PREVIEW_SCRUB_FORWARD_REUSE_FRAMES
    );
    assert_eq!(
        frame.diagnostics.forward_decode_budget_frames,
        PREVIEW_SCRUB_FORWARD_DECODE_BUDGET_FRAMES as u32
    );
    assert_eq!(frame.diagnostics.seek_index_keyframes, 4);
    assert_eq!(frame.diagnostics.seek_index_observed_packets, 12);
    assert_eq!(
        frame.diagnostics.seek_index_source,
        PreviewSeekIndexSource::ProbeBacked
    );
    assert!(frame.diagnostics.seek_index_used);
    assert_eq!(frame.diagnostics.seek_index_anchor_pts, Some(240));
}

#[test]
fn rgba_frame_diagnostics_record_hw_accel_probe_fail_closed() {
    let probe = HwAccelBackend::probe();
    let mut frame = RgbaFrame::new(
        1,
        1,
        vec![0; 4],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    frame.diagnostics = frame.diagnostics.with_hw_accel_probe(&probe);

    assert_eq!(frame.diagnostics.hw_accel_backend, HwAccelBackend::None);
    assert!(!frame.diagnostics.native_decoder_active);
    assert!(!frame.diagnostics.zero_copy_active);
    assert_eq!(
        frame.diagnostics.decoded_frame_residency,
        DecodedFrameResidency::CpuRgba
    );
    assert_eq!(frame.diagnostics.gpu_frame_handle_kind, None);
    assert_eq!(
        frame.diagnostics.hardware_decode_blocker,
        PreviewHardwareDecodeBlocker::TextureResidencyNotConnected
    );
}

#[test]
fn decoded_surface_format_maps_native_yuv_candidates() {
    assert_eq!(
        decoded_surface_format_from_pixel(ffmpeg::util::format::pixel::Pixel::NV12),
        DecodedVideoSurfaceFormat::Nv12
    );
    assert_eq!(
        decoded_surface_format_from_pixel(ffmpeg::util::format::pixel::Pixel::P010LE),
        DecodedVideoSurfaceFormat::P010
    );
    assert_eq!(
        decoded_surface_format_from_pixel(ffmpeg::util::format::pixel::Pixel::YUV420P10LE),
        DecodedVideoSurfaceFormat::Yuv420p10le
    );
    assert_eq!(
        decoded_surface_format_from_pixel(ffmpeg::util::format::pixel::Pixel::RGBA),
        DecodedVideoSurfaceFormat::Rgba8
    );
}

#[test]
fn decoded_video_sampling_reads_frame_range_chroma_and_bit_depth() {
    let mut frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::P010LE, 16, 16);
    frame.set_color_range(ffmpeg::util::color::Range::MPEG);
    frame.set_color_space(ffmpeg::util::color::Space::SMPTE170M);
    unsafe {
        (*frame.as_mut_ptr()).chroma_location = ffmpeg::util::chroma::Location::Left.into();
    }

    assert_eq!(
        decoded_video_sampling_from_frame(&frame),
        DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Smpte170M,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Left,
            bit_depth: 10,
        }
    );
}

#[test]
fn decoded_video_sampling_distinguishes_missing_and_unsupported_matrices() {
    let mut frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::P010LE, 16, 16);
    assert_eq!(
        decoded_video_sampling_from_frame(&frame).matrix,
        DecodedVideoMatrix::Unknown
    );

    frame.set_color_space(ffmpeg::util::color::Space::BT2020CL);
    assert_eq!(
        decoded_video_sampling_from_frame(&frame).matrix,
        DecodedVideoMatrix::Unsupported
    );
}

#[test]
fn cpu_rgba_contract_uses_explicit_bt2020_matrix_and_limited_range() {
    let mut frame = ffmpeg::util::frame::video::Video::new(
        ffmpeg::util::format::pixel::Pixel::YUV420P10LE,
        16,
        16,
    );
    frame.set_color_space(ffmpeg::util::color::Space::BT2020NCL);
    frame.set_color_range(ffmpeg::util::color::Range::MPEG);

    let contract = resolve_cpu_rgba_contract(
        &frame,
        PreviewSourceColorContract::automatic(ColorSpace::Rec2100Pq, DecodedVideoRange::Limited),
        Path::new("bt2020-pq.mov"),
    )
    .expect("BT.2020 NCL must resolve exactly");

    assert_eq!(
        contract.applied_matrix,
        DecodedVideoMatrix::Bt2020NonConstant
    );
    assert_eq!(contract.applied_range, DecodedVideoRange::Limited);
    assert_eq!(contract.source.color_space(), Some(ColorSpace::Rec2100Pq));
}

#[test]
fn data_texture_cpu_contract_accepts_rgb_and_rejects_yuv_before_swscale() {
    let data = PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull);
    let rgb =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGB24, 16, 16);
    let contract = resolve_cpu_rgba_contract(&rgb, data, Path::new("technical-rgb.exr"))
        .expect("RGB technical channels require no color matrix");
    assert_eq!(contract.encoding, DecodedRgbaEncoding::DataTexture);
    assert_eq!(contract.applied_matrix, DecodedVideoMatrix::Rgb);

    let mut yuv =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);
    yuv.set_color_space(ffmpeg::util::color::Space::BT709);
    yuv.set_color_range(ffmpeg::util::color::Range::MPEG);
    let error = resolve_cpu_rgba_contract(&yuv, data, Path::new("technical-yuv.mov"))
        .expect_err("a YCbCr matrix would change technical channels");
    assert!(error.to_string().contains("data-texture materialization requires RGB/GBR"));
}

#[test]
fn cpu_rgba_contract_rejects_yuv_without_explicit_matrix_evidence() {
    let frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);

    let error = resolve_cpu_rgba_contract(
        &frame,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        Path::new("untagged-rec709.mov"),
    )
    .expect_err("RGB color identity must not synthesize a missing YUV matrix");
    assert!(error.to_string().contains("YUV matrix is unspecified"));

    let policy_contract = resolve_cpu_rgba_contract(
        &frame,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited)
            .with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709),
        Path::new("policy-untagged-rec709.mov"),
    )
    .expect("an explicit source-policy fallback must authorize conversion");
    assert_eq!(policy_contract.applied_matrix, DecodedVideoMatrix::Bt709);

    let mut tagged_yuv = frame;
    tagged_yuv.set_color_space(ffmpeg::util::color::Space::BT709);
    let srgb_contract = resolve_cpu_rgba_contract(
        &tagged_yuv,
        PreviewSourceColorContract::automatic(ColorSpace::Srgb, DecodedVideoRange::Limited),
        Path::new("srgb-transfer-yuv.mov"),
    )
    .expect("decoded YUV matrix remains authoritative for an RGB-defined source space");
    assert_eq!(srgb_contract.applied_matrix, DecodedVideoMatrix::Bt709);

    let mut rgb_matrix_yuv = tagged_yuv;
    rgb_matrix_yuv.set_color_space(ffmpeg::util::color::Space::RGB);
    let error = resolve_cpu_rgba_contract(
        &rgb_matrix_yuv,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        Path::new("yuv-with-rgb-matrix.mov"),
    )
    .expect_err("YUV sampling cannot execute with RGB/GBR matrix metadata");
    assert!(error.to_string().contains("cannot use RGB/GBR matrix"));
}

#[test]
fn cpu_rgba_contract_honors_resolved_source_range_over_frame_tag() {
    let mut frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);
    frame.set_color_space(ffmpeg::util::color::Space::BT709);
    frame.set_color_range(ffmpeg::util::color::Range::MPEG);

    let contract = resolve_cpu_rgba_contract(
        &frame,
        PreviewSourceColorContract::from_interpretation(
            ColorSpace::Rec709,
            mondrian_core::timeline_data::MediaRangeInterpretation::Override {
                range: mondrian_core::timeline_data::MediaSignalRange::Full,
            },
            DecodedVideoRange::Limited,
        ),
        Path::new("incorrect-limited-tag.mov"),
    )
    .expect("resolved app contract must override an incorrect frame range tag");

    assert_eq!(contract.applied_range, DecodedVideoRange::Full);
}

#[test]
fn cpu_rgba_contract_auto_prefers_frame_range_over_probe_fallback() {
    let mut frame =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);
    frame.set_color_space(ffmpeg::util::color::Space::BT709);
    frame.set_color_range(ffmpeg::util::color::Range::JPEG);

    let contract = resolve_cpu_rgba_contract(
        &frame,
        PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        Path::new("frame-full-probe-limited.mov"),
    )
    .expect("automatic range must prefer the decoded frame fact");

    assert_eq!(contract.applied_range, DecodedVideoRange::Full);
}

#[test]
fn cpu_rgba_contract_keeps_explicit_matrix_and_rejects_constant_luminance() {
    let mut conflict =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV420P, 16, 16);
    conflict.set_color_space(ffmpeg::util::color::Space::BT709);
    conflict.set_color_range(ffmpeg::util::color::Range::MPEG);
    let contract = resolve_cpu_rgba_contract(
        &conflict,
        PreviewSourceColorContract::automatic(ColorSpace::Rec2020, DecodedVideoRange::Limited),
        Path::new("conflict.mov"),
    )
    .expect("explicit decoded matrix remains authoritative");
    assert_eq!(contract.applied_matrix, DecodedVideoMatrix::Bt709);

    conflict.set_color_space(ffmpeg::util::color::Space::BT2020CL);
    let error = resolve_cpu_rgba_contract(
        &conflict,
        PreviewSourceColorContract::automatic(ColorSpace::Rec2020, DecodedVideoRange::Limited),
        Path::new("bt2020-cl.mov"),
    )
    .expect_err("constant-luminance BT.2020 needs a dedicated conversion");
    assert!(error.to_string().contains("unsupported FFmpeg YUV matrix"));
}

#[test]
fn swscale_expands_bt709_limited_range_to_full_rgba() {
    fn decoded_yuv420(y: u8) -> ffmpeg::util::frame::video::Video {
        let mut frame = ffmpeg::util::frame::video::Video::new(
            ffmpeg::util::format::pixel::Pixel::YUV420P,
            4,
            4,
        );
        frame.set_color_space(ffmpeg::util::color::Space::BT709);
        frame.set_color_range(ffmpeg::util::color::Range::MPEG);
        frame.data_mut(0).fill(y);
        frame.data_mut(1).fill(128);
        frame.data_mut(2).fill(128);
        frame
    }

    let path = Path::new("limited-rec709.mov");
    let mut scaler = preview_create_rgba_scaler(
        ffmpeg::util::format::pixel::Pixel::YUV420P,
        ffmpeg::util::format::pixel::Pixel::RGBA,
        4,
        4,
        4,
        4,
        path,
    )
    .expect("create scaler");
    let black = convert_decoded_to_rgba(
        &decoded_yuv420(16),
        &mut scaler,
        path,
        test_source_color(),
        &mut None,
    )
    .expect("convert limited black");
    let white = convert_decoded_to_rgba(
        &decoded_yuv420(235),
        &mut scaler,
        path,
        test_source_color(),
        &mut None,
    )
    .expect("convert limited white");

    for pixel in black.rgba().chunks_exact(4) {
        assert_eq!(pixel, &[0, 0, 0, 255]);
    }
    for pixel in white.rgba().chunks_exact(4) {
        assert_eq!(pixel, &[255, 255, 255, 255]);
    }
    assert_eq!(black.rgba()[3], 255);
    assert_eq!(white.rgba()[3], 255);
}

#[test]
fn percentile_upper_bound_uses_sorted_nearest_rank() {
    assert_eq!(percentile_upper_bound_us([30, 10, 20].into_iter(), 95), 30);
    assert_eq!(percentile_upper_bound_us([30, 10, 20].into_iter(), 50), 20);
    assert_eq!(percentile_upper_bound_us(std::iter::empty(), 95), 0);
}

#[test]
fn preview_decode_stage_durations_accumulate_saturating() {
    let mut durations = PreviewDecodeStageDurations {
        session_open_us: u64::MAX,
        output_lease_wait_us: 1,
        cache_lookup_us: 2,
        seek_us: 3,
        packet_decode_us: 4,
        hardware_transfer_us: 5,
        swscale_us: 6,
        rgba_copy_us: 7,
        external_process_us: 8,
    };

    durations.accumulate(PreviewDecodeStageDurations {
        session_open_us: 1,
        output_lease_wait_us: 10,
        cache_lookup_us: 20,
        seek_us: 30,
        packet_decode_us: 40,
        hardware_transfer_us: 50,
        swscale_us: 60,
        rgba_copy_us: 70,
        external_process_us: 80,
    });

    assert_eq!(durations.session_open_us, u64::MAX);
    assert_eq!(durations.output_lease_wait_us, 11);
    assert_eq!(durations.cache_lookup_us, 22);
    assert_eq!(durations.seek_us, 33);
    assert_eq!(durations.packet_decode_us, 44);
    assert_eq!(durations.hardware_transfer_us, 55);
    assert_eq!(durations.swscale_us, 66);
    assert_eq!(durations.rgba_copy_us, 77);
    assert_eq!(durations.external_process_us, 88);
}

#[test]
fn rgba_frame_diagnostics_record_cpu_residency_and_cache_hits() {
    let frame = RgbaFrame::new(
        2,
        1,
        vec![0; 8],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    )
    .with_elapsed(std::time::Duration::from_micros(42))
    .with_temporal_selection(24_000, Some(DecodedTemporalExtent::point(18_000)));

    assert_eq!(
        frame.diagnostics.path,
        PreviewDecodePath::InProcessFfmpegCpuRgba
    );
    assert_eq!(frame.diagnostics.elapsed_us, 42);
    assert!(!frame.diagnostics.cache_hit);
    assert!(!frame.diagnostics.external_process);
    assert!(frame.diagnostics.cpu_resident);
    assert_eq!(
        frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Unspecified
    );
    assert!(!frame.diagnostics.forward_reused);
    assert!(!frame.diagnostics.seek_index_available);
    assert_eq!(frame.diagnostics.seek_index_keyframes, 0);
    assert_eq!(frame.diagnostics.seek_index_observed_packets, 0);
    assert!(!frame.diagnostics.seek_index_used);
    assert_eq!(frame.diagnostics.seek_index_anchor_pts, None);
    assert_eq!(
        frame.diagnostics.threading_kind,
        PreviewDecodeThreadingKind::None
    );
    assert_eq!(frame.diagnostics.threading_count, 0);
    assert_eq!(
        frame.diagnostics.access_mode,
        PreviewDecodeAccessMode::RandomAccessStillFrame
    );
    assert_eq!(
        frame.diagnostics.seek_strategy,
        PreviewDecodeSeekStrategy::KeyframeBefore
    );
    assert_eq!(frame.diagnostics.forward_reuse_frame_window, 0);
    assert_eq!(frame.diagnostics.forward_decode_budget_frames, 0);
    let reused = frame
        .clone()
        .with_session_disposition(PreviewDecodeSessionDisposition::Reused)
        .with_forward_reused(true);
    assert_eq!(
        reused.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert!(reused.diagnostics.forward_reused);

    let ring_hit = frame.into_playback_ring_hit(std::time::Duration::from_micros(2));
    assert_eq!(
        ring_hit.diagnostics.path,
        PreviewDecodePath::PlaybackSessionRingHit
    );
    assert_eq!(ring_hit.diagnostics.elapsed_us, 2);
    assert!(ring_hit.diagnostics.cache_hit);
    assert!(ring_hit.diagnostics.cpu_resident);
    assert_eq!(
        ring_hit.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::BypassedCache
    );
    assert_eq!(
        ring_hit.diagnostics.access_mode,
        PreviewDecodeAccessMode::PlaybackCursor
    );
    assert_eq!(
        ring_hit.diagnostics.forward_reuse_frame_window,
        PREVIEW_PLAYBACK_FORWARD_REUSE_FRAMES
    );
    assert_eq!(
        ring_hit.diagnostics.forward_decode_budget_frames,
        PREVIEW_EXACT_FORWARD_DECODE_BUDGET_FRAMES as u32
    );
    assert_eq!(ring_hit.diagnostics.requested_pts, Some(24_000));
    assert_eq!(ring_hit.diagnostics.selected_pts, Some(18_000));
    assert!(ring_hit.diagnostics.temporal_approximation);

    let rebound = PreviewDecodedFramePayload::CpuRgba(ring_hit)
        .with_temporal_selection(18_000, Some(DecodedTemporalExtent::point(18_000)));
    let PreviewDecodedFramePayload::CpuRgba(rebound) = rebound else {
        panic!("RGBA cache payload changed kind");
    };
    assert_eq!(rebound.diagnostics.requested_pts, Some(18_000));
    assert_eq!(rebound.diagnostics.selected_pts, Some(18_000));
    assert!(!rebound.diagnostics.temporal_approximation);
}

#[test]
fn hardware_execution_provenance_survives_playback_ring_reuse() {
    let mut frame = RgbaFrame::new(
        2,
        1,
        vec![0; 8],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    frame.diagnostics.native_decoder_active = true;
    frame.diagnostics.hardware_decode_observed = Some(true);
    frame.diagnostics.hardware_decode_cpu_transfer_observed = true;
    frame.diagnostics.hw_accel_backend = HwAccelBackend::D3D11VA;
    frame.diagnostics.decoded_surface_format = DecodedVideoSurfaceFormat::P010;
    frame.diagnostics.decoded_video_sampling.bit_depth = 10;
    let frame = frame.with_decode_execution();
    let expected = PreviewDecodeExecutionPath::NativeCpuTransfer {
        backend: HwAccelBackend::D3D11VA,
        hardware_decode_observed: Some(true),
        surface: DecodedVideoSurfaceFormat::P010,
        sampling: frame.diagnostics.decoded_video_sampling,
    };
    assert_eq!(frame.decode_execution, expected);

    let ring_hit = frame.into_playback_ring_hit(std::time::Duration::from_micros(2));
    assert_eq!(ring_hit.decode_execution, expected);
    assert!(!ring_hit.diagnostics.hardware_decode_cpu_transfer_observed);
    assert_eq!(ring_hit.diagnostics.hardware_decode_observed, None);
}

#[test]
fn videotoolbox_cpu_transfer_preserves_unobserved_execution_through_ring_reuse() {
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferHardwareDecode,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );
    plan.probe.candidate_backend = Some(HwAccelBackend::VideoToolbox);
    plan.mark_hardware_cpu_transfer_configured(HwAccelBackend::VideoToolbox);
    plan.mark_hardware_cpu_transfer_observed();
    assert!(plan.probe.native_decoder_active);
    assert_eq!(plan.probe.hardware_decode_observed, None);

    let mut frame = RgbaFrame::new(
        2,
        1,
        vec![0; 8],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    frame.diagnostics.stage_durations.hardware_transfer_us = 101;
    let payload = PreviewDecodedFramePayload::CpuRgba(frame)
        .with_cpu_provenance(&plan, DecodedVideoSurfaceFormat::P010);
    let mut ring = PreviewPlaybackRing::new(1, payload.reserved_cpu_bytes());
    let interval = DecodedTemporalExtent::point(0).with_successor(10);
    assert!(ring.put(interval, payload));
    let PreviewDecodedFramePayload::CpuRgba(frame) = ring.confirmed_pixels(interval).unwrap()
    else {
        panic!("expected transferred CPU pixels");
    };
    assert_eq!(frame.diagnostics.stage_durations.hardware_transfer_us, 0);
    let expected = frame.decode_execution;
    assert!(matches!(
        expected,
        PreviewDecodeExecutionPath::NativeCpuTransfer {
            backend: HwAccelBackend::VideoToolbox,
            hardware_decode_observed: None,
            ..
        }
    ));
    let ring_hit = frame.into_playback_ring_hit(std::time::Duration::from_micros(2));
    assert_eq!(ring_hit.decode_execution, expected);
    assert_eq!(ring_hit.diagnostics.hardware_decode_observed, None);
}

#[test]
fn videotoolbox_native_surface_keeps_execution_observation_unavailable() {
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::PreferGpuResident,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Auto,
        ffmpeg::codec::Id::H264,
        None,
    );
    plan.probe.candidate_backend = Some(HwAccelBackend::VideoToolbox);
    plan.mark_gpu_resident_native_observed(DecodedGpuFrameHandleKind::CVPixelBuffer);
    let diagnostics = PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegNative)
        .with_hardware_decode_plan(&plan);
    assert!(diagnostics.native_decoder_active);
    assert!(diagnostics.zero_copy_active);
    assert_eq!(diagnostics.hardware_decode_observed, None);
    assert!(matches!(
        diagnostics.execution_path(),
        PreviewDecodeExecutionPath::NativeSurface {
            backend: HwAccelBackend::VideoToolbox,
            hardware_decode_observed: None,
            ..
        }
    ));
}

#[test]
fn playback_session_ring_uses_exact_temporal_extents_and_lru_capacity() {
    let mut ring = PreviewPlaybackRing::new(2, 8);
    let frame_a = RgbaFrame::new(
        1,
        1,
        vec![1, 2, 3, 4],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let frame_b = RgbaFrame::new(
        1,
        1,
        vec![5, 6, 7, 8],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let frame_c = RgbaFrame::new(
        1,
        1,
        vec![9, 10, 11, 12],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );

    let declared = DecodedTemporalExtent::from_duration(100, 4);
    assert!(ring.put(declared, frame_a.clone()));
    assert_eq!(ring.get(100).unwrap().0, declared);
    assert!(ring.get(103).is_none(), "packet duration is not a boundary");
    let confirmed = declared.with_successor(104);
    ring.confirm_extent(confirmed);
    assert!(ring.put(
        DecodedTemporalExtent::from_duration(110, 10),
        frame_b.clone()
    ));

    let (hit_extent, PreviewDecodedFramePayload::CpuRgba(hit)) =
        ring.get(103).expect("inside the cached presentation interval")
    else {
        panic!("RGBA ring entry changed payload kind");
    };
    assert_eq!(hit_extent, confirmed);
    assert_eq!(hit.rgba(), frame_a.rgba());
    assert!(ring.get(104).is_none());

    assert!(ring.put(
        DecodedTemporalExtent::from_duration(120, 10),
        frame_c.clone()
    ));

    assert!(ring.get(110).is_none());
    let (_, PreviewDecodedFramePayload::CpuRgba(recent)) = ring.get(100).expect("recently used")
    else {
        panic!("recent RGBA ring entry changed payload kind");
    };
    assert_eq!(recent.rgba(), frame_a.rgba());
    let (_, PreviewDecodedFramePayload::CpuRgba(newest)) = ring.get(120).expect("newest") else {
        panic!("newest RGBA ring entry changed payload kind");
    };
    assert_eq!(newest.rgba(), frame_c.rgba());
}

#[test]
fn playback_ring_protects_only_the_confirmed_replacement_for_a_decoded_picture() {
    let frame = RgbaFrame::new(
        1,
        1,
        vec![1, 2, 3, 4],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let declared = DecodedTemporalExtent::from_duration(10, 5);
    let confirmed = declared.with_successor(15);
    for (replacement, kept) in [
        (declared, false),
        (declared.with_successor(16), false),
        (confirmed, true),
    ] {
        let mut ring = PreviewPlaybackRing::new(2, 8);
        assert!(ring.put(confirmed, frame.clone()));
        assert!(ring.put(DecodedTemporalExtent::point(20), frame.clone()));
        assert_eq!(ring.promote_confirmed(replacement), kept);
        assert!(ring.put(DecodedTemporalExtent::point(30), frame.clone()));
        assert_eq!(ring.reserved_bytes(), 8);
        assert_eq!(ring.get(14).is_some(), kept);
        assert!(ring.get(15).is_none());
        assert_eq!(ring.get(20).is_none(), kept);
    }
}

#[test]
fn playback_ring_applies_observed_boundaries_without_promoting_pixels() {
    let mut ring = PreviewPlaybackRing::new(2, 8);
    let frame = RgbaFrame::new(
        1,
        1,
        vec![1, 2, 3, 4],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let short = DecodedTemporalExtent::from_duration(10, 2);
    let long = DecodedTemporalExtent::from_duration(20, 8);
    assert!(ring.put(short, frame.clone()));
    assert!(ring.put(long, frame.clone()));
    assert!(ring.confirmed_pixels(long).is_none());
    assert!(ring.confirmed_pixels(long.with_successor(28)).is_none());
    assert!(
        ring.get(24).is_none(),
        "overlapping VFR duration is unconfirmed"
    );
    ring.confirm_extent(short.with_successor(15));
    assert_eq!(ring.get(14).unwrap().0, short.with_successor(15));
    assert!(ring.get(15).is_none());
    ring.confirm_extent(long.with_successor(24));
    ring.confirm_extent(long);
    assert!(ring.confirmed_pixels(long.with_successor(28)).is_none());
    assert!(ring.confirmed_pixels(long.with_successor(24)).is_some());
    assert!(ring.get(24).is_none());
    assert_eq!(ring.reserved_bytes(), 8);

    // Updating the older entry must not displace the last picture actually read.
    assert!(ring.put(DecodedTemporalExtent::point(30), frame));
    assert!(ring.get(20).is_none());
    assert!(ring.get(14).is_some());
}

#[test]
fn playback_session_ring_rejects_oversize_frames_and_evicts_by_bytes() {
    let mut ring = PreviewPlaybackRing::new(8, 12);
    let frame = |value, bytes| {
        RgbaFrame::new(
            (bytes / 4) as u32,
            1,
            vec![value; bytes],
            test_rgba_contract(),
            PreviewDecodePath::InProcessFfmpegCpuRgba,
        )
    };

    assert!(ring.put(DecodedTemporalExtent::from_duration(10, 1), frame(1, 8)));
    assert!(ring.put(DecodedTemporalExtent::from_duration(20, 1), frame(2, 8)));
    assert_eq!(ring.reserved_bytes(), 8);
    assert!(ring.get(10).is_none());
    assert!(ring.get(20).is_some());

    assert!(!ring.put(DecodedTemporalExtent::from_duration(30, 1), frame(3, 16)));
    assert_eq!(ring.reserved_bytes(), 8);
    assert!(ring.get(30).is_none());
}

#[test]
fn rgba_frame_clone_shares_pixel_payload() {
    let frame = RgbaFrame::new(
        2,
        1,
        vec![0, 64, 128, 255, 255, 128, 64, 32],
        test_rgba_contract(),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let cloned = frame.clone();

    assert!(std::sync::Arc::ptr_eq(&frame.data, &cloned.data));
    assert_eq!(cloned.rgba(), frame.rgba());
    assert_eq!(frame.into_data(), vec![0, 64, 128, 255, 255, 128, 64, 32]);
}

#[test]
fn native_decoded_frame_payload_forces_gpu_residency_diagnostics() {
    let handle = test_native_handle(DecodedGpuFrameHandleKind::D3D11Texture2D, 7);
    let frame = PreviewNativeDecodedFrame::new(
        1920,
        1080,
        handle.clone(),
        DecodedVideoSurfaceFormat::P010,
        p010_native_sampling(),
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect("valid native frame");

    assert_eq!(frame.width, 1920);
    assert_eq!(frame.height, 1080);
    assert_eq!(frame.handle, handle);
    assert_eq!(
        frame.handle_kind(),
        DecodedGpuFrameHandleKind::D3D11Texture2D
    );
    assert_eq!(frame.surface_format, DecodedVideoSurfaceFormat::P010);
    assert!(!frame.diagnostics.cpu_resident);
    assert_eq!(
        frame.diagnostics.decoded_frame_residency,
        DecodedFrameResidency::GpuTexture
    );
    assert_eq!(
        frame.diagnostics.gpu_frame_handle_kind,
        Some(DecodedGpuFrameHandleKind::D3D11Texture2D)
    );
    assert_eq!(
        frame.diagnostics.decoded_surface_format,
        DecodedVideoSurfaceFormat::P010
    );
    assert_eq!(
        frame.diagnostics.decoded_video_sampling,
        p010_native_sampling()
    );
}

#[test]
fn native_decoded_frame_handle_retains_resource_until_last_clone_drops() {
    let drops = Arc::new(AtomicUsize::new(0));
    let handle = PreviewNativeDecodedFrameHandle::new(TestNativeDecodedFrameResource {
        kind: DecodedGpuFrameHandleKind::D3D11Texture2D,
        id: NonZeroU64::new(17).expect("non-zero test id"),
        drops: Some(Arc::clone(&drops)),
    });
    let cloned = handle.clone();
    let separate_same_id = PreviewNativeDecodedFrameHandle::new(TestNativeDecodedFrameResource {
        kind: DecodedGpuFrameHandleKind::D3D11Texture2D,
        id: NonZeroU64::new(17).expect("non-zero test id"),
        drops: None,
    });

    assert_eq!(handle.kind(), DecodedGpuFrameHandleKind::D3D11Texture2D);
    assert_eq!(handle.id().get(), 17);
    assert_eq!(handle, cloned);
    assert_ne!(handle, separate_same_id);
    assert!(handle.resource::<TestNativeDecodedFrameResource>().is_some());

    drop(handle);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(cloned);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn ffmpeg_native_resource_retains_d3d11_surface_buffer_and_abi_view() {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::D3D11);
    frame.set_width(1920);
    frame.set_height(1080);
    let texture = std::ptr::NonNull::<u8>::dangling().as_ptr();
    // SAFETY: The test frame owns the AVBufferRef assigned to buf[0]. The
    // synthetic data pointers are never dereferenced; they only exercise
    // FFmpeg's documented D3D11 texture-plus-slice metadata ABI.
    let source_buffer = unsafe {
        let raw = frame.as_mut_ptr();
        let buffer = ffmpeg::ffi::av_buffer_alloc(1);
        assert!(
            !buffer.is_null(),
            "test AVBufferRef allocation must succeed"
        );
        (*raw).buf[0] = buffer;
        (*raw).data[0] = texture;
        (*raw).data[1] = 3usize as *mut u8;
        buffer
    };
    // SAFETY: source_buffer remains owned by frame.
    assert_eq!(
        unsafe { ffmpeg::ffi::av_buffer_get_ref_count(source_buffer) },
        1
    );

    let resource = FfmpegNativeDecodedFrameResource::retain(&frame)
        .expect("D3D11 frame with a ref-counted surface must be retained");
    // SAFETY: source_buffer remains owned by frame and the retained resource.
    assert_eq!(
        unsafe { ffmpeg::ffi::av_buffer_get_ref_count(source_buffer) },
        2
    );
    let handle = PreviewNativeDecodedFrameHandle::new(resource);
    drop(frame);

    let retained = handle
        .resource::<FfmpegNativeDecodedFrameResource>()
        .expect("native handle must preserve its concrete FFmpeg resource");
    // SAFETY: retained owns the cloned AVFrame and its buf[0] reference.
    let retained_buffer = unsafe { (*retained.retained_frame_ptr()).buf[0] };
    assert!(!retained_buffer.is_null());
    // SAFETY: retained_buffer remains owned by retained.
    assert_eq!(
        unsafe { ffmpeg::ffi::av_buffer_get_ref_count(retained_buffer) },
        1
    );
    assert_eq!(
        retained.pixel_format(),
        ffmpeg::util::format::pixel::Pixel::D3D11
    );
    let view = retained
        .d3d11_texture()
        .expect("preferred D3D11 frame must expose its texture ABI view");
    assert_eq!(view.texture_ptr(), texture.cast());
    assert_eq!(view.array_slice(), 3);
}

#[cfg(all(mondrian_ffmpeg_7_1, target_pointer_width = "64"))]
#[test]
fn ffmpeg_native_resource_retains_d3d12_resource_and_fence_abi() {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::D3D12);
    frame.set_width(3840);
    frame.set_height(2160);
    let texture = std::ptr::NonNull::<u8>::dangling().as_ptr().cast::<c_void>();
    let fence = std::ptr::NonNull::<u16>::dangling().as_ptr().cast::<c_void>();
    // Header-defined 64-bit words, deliberately independent of the Rust mirror.
    // The event must differ from the fence so a one-word ABI shift cannot pass.
    let event = 0xbe4_u64;
    #[cfg(not(mondrian_ffmpeg_d3d12va_frame_v2))]
    let descriptor = [texture as u64, fence as u64, event, 42];
    #[cfg(mondrian_ffmpeg_d3d12va_frame_v2)]
    let descriptor = [texture as u64, 0, fence as u64, event, 42, 0];
    // SAFETY: the AVBufferRef owns the entire native descriptor and AVFrame
    // clones retain that buffer. Fake pointers are inspected but never invoked.
    let source_buffer = unsafe {
        let raw = frame.as_mut_ptr();
        let buffer = ffmpeg::ffi::av_buffer_alloc(std::mem::size_of_val(&descriptor));
        assert!(
            !buffer.is_null(),
            "test AVBufferRef allocation must succeed"
        );
        (*raw).buf[0] = buffer;
        std::ptr::copy_nonoverlapping(
            descriptor.as_ptr().cast::<u8>(),
            (*buffer).data,
            std::mem::size_of_val(&descriptor),
        );
        (*raw).data[0] = (*buffer).data;
        buffer
    };
    // SAFETY: source_buffer remains owned by frame.
    assert_eq!(
        unsafe { ffmpeg::ffi::av_buffer_get_ref_count(source_buffer) },
        1
    );

    let resource = FfmpegNativeDecodedFrameResource::retain(&frame)
        .expect("D3D12 frame with a ref-counted resource must be retained");
    // SAFETY: source_buffer remains owned by frame and resource.
    assert_eq!(
        unsafe { ffmpeg::ffi::av_buffer_get_ref_count(source_buffer) },
        2
    );
    let handle = PreviewNativeDecodedFrameHandle::new(resource);
    drop(frame);

    let retained = handle
        .resource::<FfmpegNativeDecodedFrameResource>()
        .expect("native handle must preserve the concrete FFmpeg resource");
    let view = retained.d3d12_texture().expect("D3D12 ABI view");
    assert_eq!(view.texture_ptr(), texture);
    assert_eq!(view.fence_ptr(), fence);
    assert_eq!(view.fence_value(), 42);
}

#[test]
fn ffmpeg_native_resource_rejects_software_frames() {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::RGBA);

    let error = FfmpegNativeDecodedFrameResource::retain(&frame)
        .expect_err("software RGBA must not masquerade as a native decoder surface");
    assert_eq!(
        error,
        FfmpegNativeDecodedFrameResourceError::UnsupportedPixelFormat {
            pixel_format: ffmpeg::util::format::pixel::Pixel::RGBA,
        }
    );
}

#[test]
fn ffmpeg_legacy_d3d11va_frame_does_not_use_preferred_texture_abi() {
    let mut frame = ffmpeg::util::frame::video::Video::empty();
    frame.set_format(ffmpeg::util::format::pixel::Pixel::D3D11VA_VLD);
    // SAFETY: The frame allocation is alive for this parse call.
    let raw = unsafe {
        std::ptr::NonNull::new(frame.as_mut_ptr()).expect("AVFrame allocation must succeed")
    };
    let error =
        super::parse_ffmpeg_d3d11_texture(raw, ffmpeg::util::format::pixel::Pixel::D3D11VA_VLD)
            .expect_err("legacy D3D11VA layout must fail the preferred D3D11 ABI contract");
    assert_eq!(
        error,
        FfmpegNativeDecodedFrameResourceError::NotPreferredD3D11Frame {
            pixel_format: ffmpeg::util::format::pixel::Pixel::D3D11VA_VLD,
        }
    );
}

#[test]
fn native_surface_format_requires_explicit_nv12_or_p010_layout() {
    assert_eq!(
        decoded_native_surface_format_from_software_format(
            ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_NV12,
        )
        .expect("NV12 hardware layout must be supported"),
        DecodedVideoSurfaceFormat::Nv12
    );
    assert_eq!(
        decoded_native_surface_format_from_software_format(
            ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_P010LE,
        )
        .expect("P010 hardware layout must be supported"),
        DecodedVideoSurfaceFormat::P010
    );
    assert!(matches!(
        decoded_native_surface_format_from_software_format(
            ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
        ),
        Err(
            super::PreviewNativeFrameMaterializationError::UnsupportedHardwareSurfaceFormat {
                software_format: ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
            }
        )
    ));
}

#[test]
fn gpu_preferred_software_frame_falls_back_with_structured_reason() {
    let decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA, 2, 2);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    plan.request = PreviewHardwareDecodeRequest::PreferGpuResident;
    let mut scaler = None;
    let mut scaler_source_format = None;
    let mut scaler_color_contract = None;
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut scaler,
        &mut scaler_source_format,
        &mut scaler_color_contract,
        2,
        2,
        Path::new("synthetic-rgba"),
        test_source_color(),
    )
    .expect("GPU preference may fall back to CPU RGBA with diagnostics");

    assert!(matches!(payload, PreviewDecodedFramePayload::CpuRgba(_)));
    assert_eq!(
        plan.native_decode_fallback,
        Some(PreviewNativeDecodeFallback::SoftwareFrame)
    );
}

#[test]
fn full_source_grid_fit_preserves_odd_extent_at_identity_and_looser_bounds() {
    for (width, height) in [(3, 5), (1921, 1081)] {
        for (max_width, max_height) in [
            (width, height),
            (width + 17, height + 19),
            (width, height + 19),
            (width + 17, height),
        ] {
            assert_eq!(
                super::external_decode::fit_target_size(
                    width,
                    height,
                    Some(max_width),
                    Some(max_height),
                ),
                (width, height),
                "full source {width}x{height} within {max_width}x{max_height}",
            );
        }
    }
}

#[test]
fn full_source_grid_fit_preserves_extent_without_two_positive_bounds() {
    for (width, height) in [(3, 5), (1921, 1081)] {
        for (max_width, max_height) in [
            (None, None),
            (Some(1), None),
            (None, Some(1)),
            (Some(0), Some(1)),
            (Some(1), Some(0)),
        ] {
            assert_eq!(
                super::external_decode::fit_target_size(width, height, max_width, max_height),
                (width, height),
                "incomplete bounds {max_width:?}x{max_height:?}",
            );
        }
    }
}

#[test]
fn full_source_grid_fit_keeps_existing_even_downscale_policy() {
    for (source, bounds, expected) in [
        ((1920, 1080), (960, 540), (960, 540)),
        ((1921, 1081), (961, 541), (960, 540)),
        ((3, 5), (2, 3), (2, 2)),
        ((1920, 1080), (1000, 1000), (1000, 562)),
    ] {
        assert_eq!(
            super::external_decode::fit_target_size(
                source.0,
                source.1,
                Some(bounds.0),
                Some(bounds.1),
            ),
            expected,
            "downscale {source:?} within {bounds:?}",
        );
    }
}

#[test]
fn full_source_grid_fit_materializes_every_odd_rgba_sample_across_stride() {
    const RGBA: [u8; 60] = [
        7, 17, 27, 255, 37, 47, 57, 128, 67, 77, 87, 0, 11, 21, 31, 255, 41, 51, 61, 128, 71, 81,
        91, 0, 13, 23, 33, 255, 43, 53, 63, 128, 73, 83, 93, 0, 19, 29, 39, 255, 49, 59, 69, 128,
        79, 89, 99, 0, 101, 111, 121, 255, 131, 141, 151, 128, 161, 171, 181, 0,
    ];
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA, 3, 5);
    decoded.set_color_space(ffmpeg::util::color::Space::RGB);
    decoded.set_color_range(ffmpeg::util::color::Range::JPEG);
    let stride = decoded.stride(0);
    assert!(stride > 12, "fixture must exercise padded source rows");
    assert!(decoded.data(0).len() >= stride * 5);
    decoded.data_mut(0).fill(0xe7);
    for (row, pixels) in RGBA.chunks_exact(12).enumerate() {
        decoded.data_mut(0)[row * stride..row * stride + 12].copy_from_slice(pixels);
    }

    for (max_width, max_height) in [(3, 5), (8, 9)] {
        let (width, height) = super::external_decode::fit_target_size(
            decoded.width(),
            decoded.height(),
            Some(max_width),
            Some(max_height),
        );
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::QTRLE,
            None,
        );
        let mut scaler = None;
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut scaler,
            &mut None,
            &mut None,
            width,
            height,
            Path::new("full-source-grid-odd-rgba"),
            test_source_color(),
        )
        .expect("full odd source materializes through the production CPU path");
        let PreviewDecodedFramePayload::CpuRgba(frame) = payload else {
            panic!("8-bit packed source must retain RGBA output");
        };
        assert!(scaler.is_some(), "exercise the production software scaler");
        assert_eq!((frame.width, frame.height), (3, 5));
        assert_eq!(frame.rgba().len(), RGBA.len());
        assert_eq!(frame.rgba(), &RGBA);
        assert_eq!(
            frame.diagnostics.path,
            PreviewDecodePath::InProcessFfmpegCpuRgba
        );
    }
}

#[test]
fn packed_rgb_orders_preserve_straight_color_including_zero_alpha() {
    use ffmpeg::util::format::pixel::Pixel;
    for (pixel, order) in [
        (Pixel::RGBA, [0, 1, 2, 3]),
        (Pixel::BGRA, [2, 1, 0, 3]),
        (Pixel::ARGB, [3, 0, 1, 2]),
        (Pixel::ABGR, [3, 2, 1, 0]),
    ] {
        let rgba = [32, 96, 192, 128, 64, 128, 224, 0];
        let mut decoded = ffmpeg::util::frame::video::Video::new(pixel, 2, 1);
        for (input, output) in rgba.chunks_exact(4).zip(decoded.data_mut(0).chunks_exact_mut(4)) {
            for (slot, component) in order.iter().enumerate() {
                output[slot] = input[*component];
            }
        }
        decoded.set_color_space(ffmpeg::util::color::Space::RGB);
        decoded.set_color_range(ffmpeg::util::color::Range::JPEG);
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::QTRLE,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            2,
            1,
            Path::new("packed-rgb-order"),
            test_source_color(),
        )
        .expect("packed RGB materialization");
        let PreviewDecodedFramePayload::CpuRgba(frame) = payload else {
            panic!("8-bit packed RGB must retain encoded RGBA output");
        };
        assert_eq!(&frame.data[..8], &rgba, "{pixel:?}");
    }
}

#[test]
fn high_bit_depth_cpu_materialization_preserves_encoded_float_precision() {
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA64LE, 2, 1);
    decoded.set_color_space(ffmpeg::util::color::Space::RGB);
    decoded.set_color_range(ffmpeg::util::color::Range::JPEG);
    let samples = [1_u16, 2, 3, u16::MAX, 257, 513, 1025, u16::MAX];
    for (target, sample) in decoded.data_mut(0).chunks_exact_mut(2).zip(samples) {
        target.copy_from_slice(&sample.to_le_bytes());
    }

    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        1,
        Path::new("synthetic-rgba64"),
        test_source_color(),
    )
    .expect("high-bit software frame materializes as encoded RGBA16");

    let PreviewDecodedFramePayload::CpuUnorm16(frame) = payload else {
        panic!("high-bit software frames must not quantize through RGBA8");
    };
    assert_eq!(
        frame.color_contract.encoding,
        DecodedRgbaEncoding::SourceEncodedRgb
    );
    assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 16);
    assert_eq!(frame.rgba()[0], 1);
    assert_eq!(frame.rgba()[4], 257);
    assert_eq!(frame.rgba()[3], u16::MAX);
    assert_eq!(frame.rgba()[7], u16::MAX);
    let mut stream = reduced_test_stream();
    stream.width = 2;
    stream.height = 1;
    stream.pixel_format = crate::info::PixelFormat::Rgba64le;
    stream.bit_depth = 16;
    stream.has_alpha = true;
    let directory = tempfile::tempdir().expect("source revision directory");
    let path = directory.path().join("rgba64.raw");
    std::fs::write(&path, [1, 2, 3, 4]).expect("source revision bytes");
    let source = PreviewDecodeSource::capture_probed_stream(&path, &stream)
        .expect("proven high-depth source");
    assert!(
        source.cpu_rgba_retained_bytes_per_pixel(test_source_color()) * 2
            >= std::mem::size_of_val(frame.rgba()),
        "automatic per-picture range reserves enough space for either packed or float RGB"
    );
    assert_eq!(
        source.cpu_rgba_retained_bytes_per_pixel(PreviewSourceColorContract::new(
            ColorSpace::Rec709,
            DecodedVideoRangeContract::OverrideFull,
        )) * 2,
        std::mem::size_of_val(frame.rgba()),
        "source metadata reserves the materializer's actual RGBA16 payload"
    );
}

#[test]
fn prores_4444_yuva12_preserves_straight_color_at_zero_alpha() {
    use ffmpeg::util::format::pixel::Pixel;

    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::YUVA444P12LE, 2, 1);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for (plane, samples) in [
        (0, [3000_u16, 3000]),
        (1, [2048, 2048]),
        (2, [2048, 2048]),
        (3, [0, 4095]),
    ] {
        for (x, sample) in samples.into_iter().enumerate() {
            decoded.data_mut(plane)[x * 2..x * 2 + 2].copy_from_slice(&sample.to_le_bytes());
        }
    }

    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::PRORES,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        1,
        Path::new("synthetic-prores-4444.mov"),
        test_source_color(),
    )
    .expect("YUVA 4:4:4 12-bit materializes through source-encoded Float32");
    let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
        panic!("12-bit YUVA must retain high-depth color and alpha");
    };
    assert_eq!(
        frame.diagnostics.decoded_surface_format,
        DecodedVideoSurfaceFormat::Yuva444p12le
    );
    assert!(
        frame
            .diagnostics
            .decoded_surface_format
            .descriptor()
            .expect("modeled YUVA surface")
            .has_alpha
    );
    assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 12);
    let rgba = frame.rgba();
    assert_eq!(rgba[3], 0.0);
    assert!(rgba[..3].iter().all(|component| *component > 0.5));
    assert!(
        rgba[7] == 1.0,
        "12-bit opaque alpha was not retained: {}",
        rgba[7]
    );
    for channel in 0..3 {
        assert!(rgba[channel] == rgba[4 + channel]);
    }
}

#[test]
fn prores_4444_yuva12_cpu_float_retains_full_horizontal_chroma() {
    use ffmpeg::util::format::pixel::Pixel;

    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::YUVA444P12LE, 64, 2);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for plane in 0..4 {
        let stride = decoded.stride(plane);
        for y in 0..2 {
            for x in 0..64 {
                let sample: u16 = match plane {
                    0 => 1800,
                    1 => {
                        if x % 2 == 0 {
                            800
                        } else {
                            3200
                        }
                    }
                    2 => {
                        if x % 2 == 0 {
                            3200
                        } else {
                            800
                        }
                    }
                    _ => 2048,
                };
                let start = y * stride + x * 2;
                decoded.data_mut(plane)[start..start + 2].copy_from_slice(&sample.to_le_bytes());
            }
        }
    }

    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::PRORES,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        64,
        2,
        Path::new("synthetic-prores-4444-chroma.mov"),
        test_source_color(),
    )
    .expect("12-bit 4:4:4 alpha frame materializes without chroma loss");
    let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
        panic!("high-depth 4:4:4 must retain encoded float color");
    };
    let rgba = frame.rgba();
    assert!(
        rgba[128] > rgba[132] + 0.5,
        "red chroma was reused: {:?} {:?}",
        &rgba[128..132],
        &rgba[132..136]
    );
    assert!(
        rgba[134] > rgba[130] + 0.5,
        "blue chroma was reused: {:?} {:?}",
        &rgba[128..132],
        &rgba[132..136]
    );
    assert!((rgba[3] - 2048.0 / 4095.0).abs() < 1.0e-6);
    assert!((rgba[7] - 2048.0 / 4095.0).abs() < 1.0e-6);
}

#[test]
fn proven_cpu_sampling_reservation_matches_actual_eight_and_ten_bit_payloads() {
    for (format, pixel_format, bit_depth, expected_bytes) in [
        (
            ffmpeg::util::format::pixel::Pixel::YUV420P,
            crate::info::PixelFormat::Yuv420p,
            8,
            16,
        ),
        (
            ffmpeg::util::format::pixel::Pixel::YUV420P10LE,
            crate::info::PixelFormat::Yuv420p10le,
            10,
            16,
        ),
    ] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(format, 4, 2);
        decoded.set_color_space(ffmpeg::util::color::Space::BT709);
        decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
        for plane in 0..decoded.planes() {
            decoded.data_mut(plane).fill(0);
        }
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::H264,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            4,
            2,
            Path::new("sampling-reservation"),
            test_source_color(),
        )
        .expect("actual CPU materializer");
        let retained = match payload {
            PreviewDecodedFramePayload::CpuRgba(frame) => std::mem::size_of_val(frame.rgba()),
            PreviewDecodedFramePayload::CpuFloat(frame) => std::mem::size_of_val(frame.rgba()),
            PreviewDecodedFramePayload::CpuUnorm16(frame) => std::mem::size_of_val(frame.rgba()),
            _ => panic!("CPU RGBA representation required"),
        };
        let mut stream = reduced_test_stream();
        stream.width = 4;
        stream.height = 2;
        stream.pixel_format = pixel_format;
        stream.bit_depth = bit_depth;
        let directory = tempfile::tempdir().expect("source revision directory");
        let path = directory.path().join("source.raw");
        std::fs::write(&path, [1, 2, 3, 4]).expect("source revision bytes");
        let source = PreviewDecodeSource::capture_probed_stream(&path, &stream)
            .expect("proven source sampling");
        assert_eq!(
            source.cpu_rgba_retained_bytes_per_pixel(test_source_color()),
            expected_bytes
        );
        assert_eq!(
            source.cpu_rgba_retained_bytes_per_pixel(test_source_color()) * 8,
            retained
        );
    }
}

#[test]
fn integer_yuv_cpu_materialization_preserves_subblack_and_superwhite() {
    use ffmpeg::util::format::pixel::Pixel;
    for (format, depth) in [
        (Pixel::YUV411P, 8),
        (Pixel::YUV420P, 8),
        (Pixel::YUV444P10LE, 10),
        (Pixel::YUV444P12LE, 12),
        (Pixel::YUV444P16LE, 16),
    ] {
        let scale = 1_u16 << (depth - 8);
        let bytes = if depth == 8 { 1 } else { 2 };
        let mut decoded = ffmpeg::util::frame::video::Video::new(format, 8, 2);
        decoded.set_color_space(ffmpeg::util::color::Space::SMPTE170M);
        decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
        for plane in 0..decoded.planes() {
            let stride = decoded.stride(plane);
            for data in decoded.data_mut(plane).chunks_mut(stride) {
                for (x, code) in data.chunks_exact_mut(bytes).enumerate() {
                    let value = if plane == 0 {
                        [0, 16, 235, 254][x % 4]
                    } else {
                        128
                    } * scale;
                    if bytes == 1 {
                        code[0] = value as u8;
                    } else {
                        code.copy_from_slice(&value.to_le_bytes());
                    }
                }
            }
        }
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::DVVIDEO,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            8,
            2,
            Path::new("yuv-headroom"),
            test_source_color(),
        )
        .expect("unclamped YCbCr conversion");
        let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
            panic!("YCbCr CPU output must preserve encoded Float32 headroom");
        };
        for (index, pixel) in frame.rgba().chunks_exact(4).enumerate() {
            let expected = (f32::from([0_u8, 16, 235, 254][index % 4]) - 16.0) / 219.0;
            for component in &pixel[..3] {
                assert!(
                    (component - expected).abs() < 0.0001,
                    "{format:?}: {pixel:?}, expected {expected}"
                );
            }
            assert_eq!(pixel[3], 1.0);
        }
        assert_eq!(
            frame.color_contract.applied_matrix,
            DecodedVideoMatrix::Smpte170M
        );
    }
}

#[test]
fn compact_cpu_yuv_420_retains_samples_and_owner_at_odd_extents() {
    use crate::CpuYuvSampleFormat;
    use ffmpeg::util::format::pixel::Pixel;
    for (pixel, sample_format) in [
        (Pixel::YUV420P, CpuYuvSampleFormat::Unorm8),
        (Pixel::YUV420P10LE, CpuYuvSampleFormat::Unorm16Lsb10),
        (Pixel::YUV420P12LE, CpuYuvSampleFormat::Unorm16Lsb12),
    ] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(pixel, 5, 3);
        decoded.set_color_space(ffmpeg::util::color::Space::BT709);
        decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
        for plane in 0..3 {
            decoded.data_mut(plane).fill(16 + plane as u8);
        }
        let luma_address = decoded.data(0).as_ptr();
        // AVFrame owns aligned allocations beyond the visible plane slices.
        // SAFETY: decoded owns this live AVFrame and its populated buffer refs.
        let allocation_bytes = unsafe {
            (*decoded.as_ptr())
                .buf
                .iter()
                .filter(|buffer| !buffer.is_null())
                .map(|buffer| (**buffer).size)
                .sum::<usize>()
        };
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::H264,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::CompactCpuYuv,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            5,
            3,
            Path::new("synthetic-compact-420"),
            test_source_color(),
        )
        .expect("supported 420 must not expand to RGBA");
        let PreviewDecodedFramePayload::CpuYuv(frame) = payload else {
            panic!("expected compact planes");
        };
        assert_eq!(frame.luma_plane().data().as_ptr(), luma_address);
        assert_eq!(frame.retained_bytes(), allocation_bytes);
        let mut ring = PreviewPlaybackRing::new(2, allocation_bytes - 1);
        assert!(!ring.put(DecodedTemporalExtent::from_duration(0, 1), frame.clone()));
        assert_eq!(ring.reserved_bytes(), 0);
        drop(decoded);
        assert_eq!((frame.chroma_width, frame.chroma_height), (3, 2));
        assert_eq!(frame.sample_format, sample_format);
        assert_eq!(frame.luma_plane().data()[0], 16);
        let CpuYuvChromaPlanes::Planar { cb, cr } = frame.chroma_planes() else {
            panic!("expected separate chroma planes");
        };
        assert_eq!(cb.data()[0], 17);
        assert_eq!(cr.data()[0], 18);
        assert!(cb.data().len() >= cb.bytes_per_row() as usize * 2);
        assert_eq!(frame.diagnostics.stage_durations.rgba_copy_us, 0);
        assert_eq!(frame.diagnostics.stage_durations.swscale_us, 0);
    }
}

#[test]
fn compact_cpu_yuv_semiplanar_retains_interleaved_chroma() {
    use ffmpeg::util::format::pixel::Pixel;
    for pixel in [Pixel::NV12, Pixel::P010LE] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(pixel, 6, 4);
        decoded.set_color_space(ffmpeg::util::color::Space::BT709);
        decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
        decoded.data_mut(0).fill(64);
        decoded.data_mut(1).fill(128);
        let chroma_address = decoded.data(1).as_ptr();
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::H264,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::CompactCpuYuv,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            6,
            4,
            Path::new("synthetic-compact-semiplanar"),
            test_source_color(),
        )
        .expect("hardware download layouts must retain compact planes");
        let PreviewDecodedFramePayload::CpuYuv(frame) = payload else {
            panic!("expected compact planes");
        };
        drop(decoded);
        let CpuYuvChromaPlanes::Interleaved(chroma) = frame.chroma_planes() else {
            panic!("NV12/P010 must retain interleaved chroma");
        };
        assert_eq!(chroma.data().as_ptr(), chroma_address);
        assert_eq!(chroma.data()[0], 128);
        assert_eq!((frame.chroma_width, frame.chroma_height), (3, 2));
        assert_eq!(
            frame.chroma_plane_layout(),
            CpuYuvChromaPlaneLayout::Interleaved
        );
        assert_eq!(frame.diagnostics.stage_durations.rgba_copy_us, 0);
    }
}

#[test]
fn compact_cpu_yuv_extended_planar_layouts_retain_original_planes() {
    use ffmpeg::util::format::pixel::Pixel;
    let mut rejected = Vec::new();
    for (pixel, chroma_width, bytes) in [
        (Pixel::YUV422P, 3, 1),
        (Pixel::YUVJ422P, 3, 1),
        (Pixel::YUV444P, 5, 1),
        (Pixel::YUVJ444P, 5, 1),
        (Pixel::YUV444P10LE, 5, 2),
        (Pixel::YUV444P12LE, 5, 2),
        (Pixel::YUV422P12LE, 3, 2),
    ] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(pixel, 5, 3);
        decoded.set_color_space(ffmpeg::util::color::Space::BT709);
        let full_range = matches!(pixel, Pixel::YUVJ422P | Pixel::YUVJ444P);
        decoded.set_color_range(if full_range {
            ffmpeg::util::color::Range::JPEG
        } else {
            ffmpeg::util::color::Range::MPEG
        });
        for plane in 0..3 {
            for sample in decoded.data_mut(plane).chunks_exact_mut(bytes) {
                sample.fill(0);
                sample[0] = 0x5a;
            }
        }
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::H264,
            None,
        );
        let result = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::CompactCpuYuv,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            5,
            3,
            Path::new("synthetic-planar-retention"),
            test_source_color(),
        );
        let mut frame = match result {
            Ok(PreviewDecodedFramePayload::CpuYuv(frame)) => frame,
            other => {
                rejected.push(format!("{pixel:?}: {other:?}"));
                continue;
            }
        };
        let physical_format = frame.surface_format();
        assert_eq!(
            frame.video_sampling.range,
            if full_range {
                DecodedVideoRange::Full
            } else {
                DecodedVideoRange::Limited
            }
        );
        if matches!(pixel, Pixel::YUV422P12LE | Pixel::YUV444P12LE) {
            assert_eq!(frame.sample_format.bit_depth(), 12);
            assert_eq!(
                physical_format.descriptor().expect("planar descriptor").component_bit_depth,
                12
            );
        }
        frame.diagnostics.decoded_surface_format = DecodedVideoSurfaceFormat::Unknown;
        assert_eq!(
            frame.surface_format(),
            physical_format,
            "diagnostics cannot alter the input contract"
        );
        assert_eq!((frame.chroma_width, frame.chroma_height), (chroma_width, 3));
        assert_eq!(frame.sample_format.bytes_per_component(), bytes);
        assert_eq!(frame.luma_plane().data().as_ptr(), decoded.data(0).as_ptr());
        let CpuYuvChromaPlanes::Planar { cb, cr } = frame.chroma_planes() else {
            panic!("planar storage must not be interleaved or expanded");
        };
        assert_eq!(cb.data().as_ptr(), decoded.data(1).as_ptr());
        assert_eq!(cr.data().as_ptr(), decoded.data(2).as_ptr());
        drop(decoded);
        assert_eq!(
            frame.luma_plane().data()[0],
            0x5a,
            "retained allocation remains live"
        );
        assert_eq!(frame.diagnostics.stage_durations.rgba_copy_us, 0);
    }
    assert!(
        rejected.is_empty(),
        "compact planar layouts were rejected: {rejected:?}"
    );
}

#[test]
fn compact_cpu_yuv_representation_is_exact_and_fail_closed() {
    let mut decoded = ffmpeg::util::frame::video::Video::new(
        ffmpeg::util::format::pixel::Pixel::YUV422P10LE,
        4,
        2,
    );
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::CompactCpuYuv,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        4,
        2,
        Path::new("synthetic-yuv422p10le"),
        test_source_color(),
    )
    .expect("exact YUV422P10LE representation must remain compact");
    let PreviewDecodedFramePayload::CpuYuv(frame) = payload else {
        panic!("compact representation must not expand into an RGBA payload");
    };
    assert_eq!(frame.chroma_plane_layout(), CpuYuvChromaPlaneLayout::Planar);
    let luma = frame.luma_plane();
    assert!(luma.bytes_per_row() >= 4 * 2);
    assert!(luma.data().len() >= luma.bytes_per_row() as usize * 2);
    let CpuYuvChromaPlanes::Planar { cb, cr } = frame.chroma_planes() else {
        panic!("FFmpeg YUV422P10LE must retain separate Cb and Cr planes");
    };
    assert!(cb.bytes_per_row() >= 2 * 2);
    assert_eq!(cb.bytes_per_row(), cr.bytes_per_row());
    assert!(frame.retained_bytes() >= 4 * 2 * 4);
    assert_eq!(frame.chroma_width, 2);
    assert_eq!(frame.chroma_height, 2);
    assert_eq!(
        frame.diagnostics.path,
        PreviewDecodePath::InProcessFfmpegCpuYuv
    );

    let scaled = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::CompactCpuYuv,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        1,
        Path::new("synthetic-scaled-yuv422p10le"),
        test_source_color(),
    )
    .expect("adaptive compact representation must materialize its requested extent");
    let PreviewDecodedFramePayload::CpuYuv(scaled) = scaled else {
        panic!("scaled compact representation must remain a YUV payload");
    };
    assert_eq!((scaled.width, scaled.height), (2, 1));
    assert_eq!((scaled.chroma_width, scaled.chroma_height), (1, 1));
    assert_eq!(
        scaled.chroma_plane_layout(),
        CpuYuvChromaPlaneLayout::Planar
    );
    assert!(scaled.retained_bytes() >= 2 * 4);
    assert_eq!(scaled.diagnostics.stage_durations.rgba_copy_us, 0);

    let mismatched =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA, 4, 2);
    let error = materialize_decoded_frame(
        &mismatched,
        PreviewDecodeRepresentation::CompactCpuYuv,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        4,
        2,
        Path::new("synthetic-yuv-mismatch"),
        test_source_color(),
    )
    .expect_err("compact representation must reject a decoder layout mismatch");
    assert!(error.to_string().contains("expected supported compact YUV"));
}

#[test]
fn interlaced_decoded_frame_fails_before_native_or_cpu_materialization() {
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA, 2, 2);
    // SAFETY: the test owns this AVFrame exclusively and only sets FFmpeg's public scan flag.
    unsafe {
        (*decoded.as_mut_ptr()).flags |= ffmpeg::ffi::AV_FRAME_FLAG_INTERLACED;
        #[cfg(not(mondrian_ffmpeg_8_0))]
        {
            (*decoded.as_mut_ptr()).interlaced_frame = 1;
        }
    }
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    let error = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        2,
        Path::new("synthetic-interlaced"),
        test_source_color(),
    )
    .expect_err("interlaced pixels must not bypass progressive-only admission");

    assert!(error.to_string().contains("interlaced"));
}

#[test]
fn planar_float_materialization_preserves_bits_and_interpretation_for_every_layout() {
    use ffmpeg::util::format::pixel::Pixel;

    for (pixel_format, little_endian, has_alpha, bits) in [
        #[cfg(mondrian_ffmpeg_8_0)]
        (Pixel::GBRPF16LE, true, false, 16),
        #[cfg(mondrian_ffmpeg_8_0)]
        (Pixel::GBRPF16BE, false, false, 16),
        #[cfg(mondrian_ffmpeg_8_0)]
        (Pixel::GBRAPF16LE, true, true, 16),
        #[cfg(mondrian_ffmpeg_8_0)]
        (Pixel::GBRAPF16BE, false, true, 16),
        (Pixel::GBRPF32LE, true, false, 32),
        (Pixel::GBRPF32BE, false, false, 32),
        (Pixel::GBRAPF32LE, true, true, 32),
        (Pixel::GBRAPF32BE, false, true, 32),
    ] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(pixel_format, 2, 2);
        let mut pixels = [
            [-0.25_f32, 0.000_000_1, 4.0, 0.123_456_7],
            [0.123_456_7, -0.0, 65_536.5, 0.75],
            [1.000_001, 0.3, -2.0, 0.0],
            [0.4, 0.5, 0.6, 1.0],
        ];
        if bits == 16 {
            pixels[0][1] = 2f32.powi(-24);
            pixels[1][2] = half::f16::MAX.to_f32();
            for sample in pixels.as_flattened_mut() {
                *sample = half::f16::from_f32(*sample).to_f32();
            }
        }
        if !has_alpha {
            for pixel in &mut pixels {
                pixel[3] = 1.0;
            }
        }
        for (plane, channel) in [(0, 1), (1, 2), (2, 0), (3, 3)] {
            if plane == 3 && !has_alpha {
                continue;
            }
            let stride = decoded.stride(plane);
            for (index, pixel) in pixels.iter().enumerate() {
                let sample_bytes = bits / 8;
                let start = (index / 2) * stride + (index % 2) * sample_bytes;
                let out = &mut decoded.data_mut(plane)[start..start + sample_bytes];
                if bits == 16 {
                    let value = half::f16::from_f32(pixel[channel]);
                    out.copy_from_slice(&if little_endian {
                        value.to_le_bytes()
                    } else {
                        value.to_be_bytes()
                    });
                } else {
                    let value = pixel[channel];
                    out.copy_from_slice(&if little_endian {
                        value.to_le_bytes()
                    } else {
                        value.to_be_bytes()
                    });
                }
            }
        }
        for (source_color, encoding) in [
            (
                test_linear_source_color(),
                DecodedRgbaEncoding::SourceLinearRgb,
            ),
            (test_source_color(), DecodedRgbaEncoding::SourceEncodedRgb),
            (
                PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull),
                DecodedRgbaEncoding::DataTexture,
            ),
        ] {
            let mut plan = PreviewHardwareDecodePlan::resolve(
                PreviewHardwareDecodeRequest::Auto,
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                PreviewDecodeBackend::Software,
                ffmpeg::codec::Id::EXR,
                None,
            );
            let mut scaler = None;
            let payload = materialize_decoded_frame(
                &decoded,
                PreviewDecodeRepresentation::NativeCpu,
                &mut plan,
                &mut scaler,
                &mut None,
                &mut None,
                2,
                2,
                Path::new("synthetic-float.exr"),
                source_color,
            )
            .expect("every planar float interpretation must avoid integer conversion");
            let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
                panic!("planar float materialization must retain float storage");
            };
            assert!(
                scaler.is_none(),
                "float samples must bypass integer swscale"
            );
            assert_eq!(frame.color_contract.source, source_color);
            assert_eq!(frame.color_contract.encoding, encoding);
            assert_eq!(frame.color_contract.applied_matrix, DecodedVideoMatrix::Rgb);
            assert_eq!(frame.color_contract.applied_range, DecodedVideoRange::Full);
            assert_eq!(
                usize::from(frame.diagnostics.decoded_video_sampling.bit_depth),
                bits
            );
            assert_eq!(
                frame.diagnostics.decoded_surface_format,
                DecodedVideoSurfaceFormat::Other,
                "planar source must not claim a packed RGBA surface"
            );
            let actual: Vec<_> = frame.rgba().iter().map(|value| value.to_bits()).collect();
            let expected: Vec<_> =
                pixels.as_flattened().iter().map(|value| value.to_bits()).collect();
            assert_eq!(actual, expected, "{pixel_format:?} {encoding:?}");
        }
    }
}

#[cfg(mondrian_ffmpeg_8_0)]
#[test]
fn half_openexr_file_decodes_through_the_float_preview_path() {
    use std::io::Write;

    let _session = ThreadLocalPreviewDecodeSessionGuard::new();
    let directory = tempfile::tempdir().unwrap();
    for alpha in [false, true] {
        let path = directory.path().join(if alpha { "rgba.exr" } else { "rgb.exr" });
        let format = if alpha { "gbrapf32le" } else { "gbrpf32le" };
        let green = half::f16::from_bits(1).to_f32();
        let blue = -0.25_f32;
        let red = 2.0_f32;
        let mut ffmpeg = crate::ffmpeg_command().expect("FFmpeg must be available for this test");
        ffmpeg.args([
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            format,
            "-video_size",
            "3x2",
            "-framerate",
            "24",
            "-i",
            "pipe:0",
        ]);
        if alpha {
            ffmpeg.args(["-vf", "premultiply=inplace=1:planes=0"]);
        }
        let mut child = ffmpeg
            .args([
                "-c:v",
                "exr",
                "-format",
                "half",
                "-compression",
                "zip16",
                "-frames:v",
                "1",
                "-threads",
                "1",
                "-update",
                "1",
            ])
            .arg(&path)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for value in [green, blue, red].into_iter().chain(alpha.then_some(0.0)) {
            stdin.write_all(&value.to_le_bytes().repeat(6)).unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let probe = crate::probe_media_info(&path).expect("Half EXR must probe");
        let stream = probe.primary_video().unwrap();
        let sampling = stream.proven_sampling().unwrap();
        assert_eq!(
            stream.executable_color_space(),
            Some(ColorSpace::LinearRec709)
        );
        let source_color = PreviewSourceColorContract::new(
            stream.executable_color_space().unwrap(),
            DecodedVideoRangeContract::OverrideFull,
        );
        assert_eq!(sampling.bit_depth, 16);
        assert_eq!(sampling.has_alpha, alpha);
        assert!(sampling.pixel_format.is_rgb());
        let request = covering_decode_request(
            &path,
            TimelineTime::ZERO,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            source_color,
        );
        let PreviewDecodeOutcome::FloatFrame(frame) =
            decode_preview_frame_cancellable(request, || false).expect("Half file must decode")
        else {
            panic!("Half EXR must retain floating-point RGB");
        };
        assert_eq!(
            frame.diagnostics.path,
            PreviewDecodePath::InProcessFfmpegCpuFloat
        );
        assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 16);
        #[cfg(mondrian_ffmpeg_8_1)]
        assert_eq!(
            frame.color_contract.alpha_mode,
            if alpha {
                super::decoded_frame::DecodedRgbaAlphaMode::Premultiplied
            } else {
                super::decoded_frame::DecodedRgbaAlphaMode::Straight
            },
        );
        let pixel = [red, green, blue, if alpha { 0.0 } else { 1.0 }];
        assert_eq!(frame.rgba(), pixel.repeat(6));
    }
}

#[test]
fn scene_linear_integer_rgba64_preserves_original_codes_without_quantization() {
    use ffmpeg::util::format::pixel::Pixel;
    let codes = [[0_u16, 1, 32769, 65535], [65535, 12345, 257, 10923]];
    for (format, big_endian) in [(Pixel::RGBA64LE, false), (Pixel::RGBA64BE, true)] {
        let mut decoded = ffmpeg::util::frame::video::Video::new(format, 2, 1);
        decoded.data_mut(0).fill(0xe7);
        for (pixel, values) in codes.iter().enumerate() {
            for (channel, value) in values.iter().enumerate() {
                let bytes = if big_endian {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                };
                let start = pixel * 8 + channel * 2;
                decoded.data_mut(0)[start..start + 2].copy_from_slice(&bytes);
            }
        }
        for (range, applied_range) in [
            (
                DecodedVideoRangeContract::OverrideFull,
                DecodedVideoRange::Full,
            ),
            (
                DecodedVideoRangeContract::OverrideLimited,
                DecodedVideoRange::Limited,
            ),
        ] {
            let source = PreviewSourceColorContract::new(ColorSpace::Aces2065_1, range);
            for (representation, width) in [
                (PreviewDecodeRepresentation::NativeCpu, 2),
                (
                    PreviewDecodeRepresentation::Reduced {
                        divisor: std::num::NonZeroU32::new(2).unwrap(),
                    },
                    1,
                ),
            ] {
                // Keep the old EXR + RGBA64 source: integer storage is legal
                // linear signal, and neither codec nor transfer implies float layout.
                let mut plan = PreviewHardwareDecodePlan::resolve(
                    PreviewHardwareDecodeRequest::Auto,
                    PreviewDecodeAccessMode::RandomAccessStillFrame,
                    PreviewDecodeBackend::Software,
                    ffmpeg::codec::Id::EXR,
                    None,
                );
                let mut scaler = None;
                let payload = materialize_decoded_frame(
                    &decoded,
                    representation,
                    &mut plan,
                    &mut scaler,
                    &mut None,
                    &mut None,
                    width,
                    1,
                    Path::new("integer-linear.exr"),
                    source,
                )
                .expect("integer linear RGB must materialize directly to Float32");
                let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
                    panic!("linear integer RGB must not publish UNORM storage")
                };
                assert!(
                    scaler.is_none(),
                    "integer RGB must bypass quantizing swscale"
                );
                assert_eq!((frame.width, frame.height), (width, 1));
                assert_eq!(frame.color_contract.source, source);
                assert_eq!(
                    frame.color_contract.encoding,
                    DecodedRgbaEncoding::SourceLinearRgb
                );
                assert_eq!(frame.color_contract.applied_matrix, DecodedVideoMatrix::Rgb);
                assert_eq!(frame.color_contract.applied_range, applied_range);
                assert_eq!(
                    frame.color_contract.alpha_mode,
                    super::decoded_frame::DecodedRgbaAlphaMode::Straight
                );
                // Reduced's one center is halfway between the original pixels.
                // Low codes 1, 257 and 12345 cannot survive an eight-bit intermediate.
                let expected = if width == 2 {
                    vec![[0., 1., 32769., 65535.], [65535., 12345., 257., 10923.]]
                } else {
                    vec![[32767.5, 6173., 16513., 38229.]]
                };
                assert_eq!(frame.rgba().len(), width as usize * 4);
                for (actual, codes) in frame.rgba().chunks_exact(4).zip(expected) {
                    for channel in 0..4 {
                        let expected = if channel == 3 || applied_range == DecodedVideoRange::Full {
                            codes[channel] / 65535.0_f64
                        } else {
                            (codes[channel] - 4096.0) / 56064.0_f64
                        };
                        assert!(
                            (f64::from(actual[channel]) - expected).abs() < 2.0e-7,
                            "{format:?} {applied_range:?} {width}: {} vs {expected}",
                            actual[channel]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn scene_linear_rgb24_preserves_odd_strided_full_and_reduced_signal() {
    use ffmpeg::util::format::pixel::Pixel;
    let codes: [[u8; 3]; 9] = [
        [0, 16, 255],
        [1, 64, 235],
        [128, 254, 32],
        [16, 32, 64],
        [33, 65, 129],
        [235, 200, 17],
        [255, 127, 1],
        [220, 219, 218],
        [17, 18, 19],
    ];
    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::RGB24, 3, 3);
    let stride = decoded.stride(0);
    assert!(stride > 9, "exercise actual padded RGB24 rows");
    decoded.data_mut(0).fill(0xe7);
    for (index, pixel) in codes.iter().enumerate() {
        let start = (index / 3) * stride + (index % 3) * 3;
        decoded.data_mut(0)[start..start + 3].copy_from_slice(pixel);
    }
    for (range, applied_range) in [
        (
            DecodedVideoRangeContract::OverrideFull,
            DecodedVideoRange::Full,
        ),
        (
            DecodedVideoRangeContract::OverrideLimited,
            DecodedVideoRange::Limited,
        ),
    ] {
        let source = PreviewSourceColorContract::new(ColorSpace::LinearRec709, range);
        for (representation, width) in [
            (PreviewDecodeRepresentation::NativeCpu, 3),
            (
                PreviewDecodeRepresentation::Reduced {
                    divisor: std::num::NonZeroU32::new(2).unwrap(),
                },
                2,
            ),
        ] {
            let mut plan = PreviewHardwareDecodePlan::resolve(
                PreviewHardwareDecodeRequest::Auto,
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                PreviewDecodeBackend::Software,
                ffmpeg::codec::Id::PPM,
                None,
            );
            let mut scaler = None;
            let payload = materialize_decoded_frame(
                &decoded,
                representation,
                &mut plan,
                &mut scaler,
                &mut None,
                &mut None,
                width,
                width,
                Path::new("odd-linear.ppm"),
                source,
            )
            .expect("RGB24 linear interpretation must not require physical float planes");
            let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
                panic!("linear RGB24 must publish Float32")
            };
            assert!(scaler.is_none());
            assert_eq!((frame.width, frame.height), (width, width));
            assert_eq!(frame.color_contract.source, source);
            assert_eq!(
                frame.color_contract.encoding,
                DecodedRgbaEncoding::SourceLinearRgb
            );
            assert_eq!(frame.color_contract.applied_matrix, DecodedVideoMatrix::Rgb);
            assert_eq!(frame.color_contract.applied_range, applied_range);
            assert_eq!(
                frame.color_contract.alpha_mode,
                super::decoded_frame::DecodedRgbaAlphaMode::Straight
            );
            // 3 -> 2 samples indices .25 and 1.75 on each axis. These are
            // independent literal bilinear code averages, before range expansion.
            let expected: Vec<[f64; 3]> = if width == 3 {
                codes.iter().map(|pixel| pixel.map(f64::from)).collect()
            } else {
                vec![
                    [5.25, 31.0625, 207.5625],
                    [118.3125, 196.4375, 73.3125],
                    [189.75, 122.5625, 61.5],
                    [96.9375, 92.75, 62.8125],
                ]
            };
            assert_eq!(frame.rgba().len(), expected.len() * 4);
            for (actual, expected) in frame.rgba().chunks_exact(4).zip(expected) {
                for channel in 0..3 {
                    let expected = if applied_range == DecodedVideoRange::Full {
                        expected[channel] / 255.0
                    } else {
                        (expected[channel] - 16.0) / 219.0
                    };
                    assert!(
                        (f64::from(actual[channel]) - expected).abs() < 2.0e-7,
                        "{applied_range:?} {width}: {} vs {expected}",
                        actual[channel]
                    );
                }
                assert_eq!(actual[3], 1.0);
            }
        }
    }
}

#[test]
fn unsupported_physical_float_refuses_quantization_for_every_interpretation() {
    use ffmpeg::util::format::pixel::Pixel;
    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::RGBAF32LE, 2, 1);
    let descriptor = unsafe { &*Pixel::RGBAF32LE.descriptor().unwrap().as_ptr() };
    assert_ne!(
        descriptor.flags & ffmpeg::ffi::AV_PIX_FMT_FLAG_FLOAT as u64,
        0
    );
    for (index, value) in
        [-0.25_f32, 0.1234567, 65536.5, 0.5, 4., -0., 0.3, 1.].into_iter().enumerate()
    {
        decoded.data_mut(0)[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    for source in [
        test_linear_source_color(),
        test_source_color(),
        PreviewSourceColorContract::data_texture(DecodedVideoRangeContract::OverrideFull),
    ] {
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::EXR,
            None,
        );
        let mut scaler = None;
        let error = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut scaler,
            &mut None,
            &mut None,
            2,
            1,
            Path::new("unsupported-packed-float.exr"),
            source,
        )
        .expect_err("unsupported physical float must never enter an integer conversion");
        let mondrian_core::MondrianError::DecodeFailed { reason, .. } = error else {
            panic!("unsupported float input must fail during frame decode");
        };
        assert!(reason.contains("unsupported floating-point RGB layout"));
        assert!(reason.contains("refusing integer quantization"));
        assert!(
            scaler.is_none(),
            "refuse before allocating an integer scaler"
        );
    }
}
#[test]
fn scene_linear_ffmpeg_float_frame_preserves_extended_range_rgba() {
    let pixel_format = if cfg!(target_endian = "little") {
        ffmpeg::util::format::pixel::Pixel::GBRAPF32LE
    } else {
        ffmpeg::util::format::pixel::Pixel::GBRAPF32BE
    };
    let mut decoded = ffmpeg::util::frame::video::Video::new(pixel_format, 2, 1);
    let pixels = [[-0.25_f32, 0.18, 4.0, 0.5], [0.3, 0.4, 0.5, 1.0]];
    for (plane, channel) in [(0, 1), (1, 2), (2, 0), (3, 3)] {
        let stride = decoded.stride(plane);
        let data = decoded.data_mut(plane);
        for (x, pixel) in pixels.iter().enumerate() {
            let start = x * std::mem::size_of::<f32>();
            data[start..start + std::mem::size_of::<f32>()]
                .copy_from_slice(&pixel[channel].to_ne_bytes());
        }
        assert!(stride >= 2 * std::mem::size_of::<f32>());
    }
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::EXR,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        1,
        Path::new("synthetic-linear.exr"),
        test_linear_source_color(),
    )
    .expect("scene-linear float frame should materialize without RGBA8 quantization");

    let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
        panic!("scene-linear FFmpeg float output must remain CPU float");
    };
    assert_eq!(frame.rgba(), pixels.as_flattened());
    assert_eq!(
        frame.diagnostics.decoded_frame_residency,
        DecodedFrameResidency::CpuFloat
    );
}

#[test]
fn float_preview_resize_preserves_extended_range() {
    let source = vec![
        -1.0, 0.0, 1.0, 1.0, 1.0, 2.0, 3.0, 1.0, 3.0, 4.0, 5.0, 1.0, 5.0, 6.0, 7.0, 1.0,
    ];
    let resized = super::resize_float_rgba(&source, 2, 2, 1, 1);
    assert_eq!(resized, vec![2.0, 3.0, 4.0, 1.0]);
}

#[test]
fn preferred_native_software_fallback_keeps_supported_yuv_compact() {
    let mut decoded = ffmpeg::util::frame::video::Video::new(
        ffmpeg::util::format::pixel::Pixel::YUV420P10LE,
        4,
        2,
    );
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::HEVC,
        None,
    );
    plan.request = PreviewHardwareDecodeRequest::PreferGpuResident;
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeSurface,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        4,
        2,
        Path::new("synthetic-native-fallback"),
        test_source_color(),
    )
    .expect("preferred native permits a CPU fallback");
    assert!(
        matches!(payload, PreviewDecodedFramePayload::CpuYuv(_)),
        "GPU consumers must not pay for an unnecessary CPU float expansion"
    );
    assert!(!plan.probe.native_decoder_active);
    assert!(!plan.probe.zero_copy_active);
    plan.request = PreviewHardwareDecodeRequest::RequireGpuResident;
    assert!(
        materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeSurface,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            4,
            2,
            Path::new("synthetic-native-required"),
            test_source_color(),
        )
        .is_err(),
        "required native must never pass with compact CPU planes"
    );
}

#[test]
fn gpu_required_software_frame_fails_closed() {
    let decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGBA, 2, 2);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    plan.request = PreviewHardwareDecodeRequest::RequireGpuResident;
    let error = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeSurface,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        2,
        Path::new("synthetic-rgba"),
        test_source_color(),
    )
    .expect_err("required GPU residency must not return a software frame");

    assert!(error.to_string().contains("required GPU-resident decode returned software"));
}

#[test]
fn explicit_d3d11_nv12_frame_materializes_native_without_cpu_payload() {
    let decoded = synthetic_d3d11_frame(ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_NV12);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    plan.request = PreviewHardwareDecodeRequest::PreferGpuResident;
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeSurface,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        960,
        540,
        Path::new("synthetic-d3d11"),
        test_source_color(),
    )
    .expect("explicit D3D11 NV12 frame must materialize as a native payload");

    let frame = match &payload {
        PreviewDecodedFramePayload::NativeGpu(frame) => frame,
        PreviewDecodedFramePayload::CpuRgba(_)
        | PreviewDecodedFramePayload::CpuFloat(_)
        | PreviewDecodedFramePayload::CpuUnorm16(_)
        | PreviewDecodedFramePayload::CpuYuv(_) => {
            panic!("explicit D3D11 NV12 frame must not transfer to CPU")
        }
    };
    assert_eq!(frame.width, 1920);
    assert_eq!(frame.height, 1080);
    assert_eq!(frame.surface_format, DecodedVideoSurfaceFormat::Nv12);
    assert_eq!(
        frame.diagnostics.path,
        PreviewDecodePath::InProcessFfmpegNative
    );
    assert_eq!(
        plan.decision,
        PreviewHardwareDecodeDecision::GpuResidentNative
    );
    assert_eq!(plan.native_decode_fallback, None);
}

#[cfg(mondrian_ffmpeg_7_1)]
#[test]
fn explicit_d3d12_p010_frame_materializes_native_with_decode_fence() {
    let decoded = synthetic_d3d12_frame(ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_P010LE);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::HEVC,
        None,
    );
    plan.request = PreviewHardwareDecodeRequest::RequireGpuResident;
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeSurface,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        1920,
        1080,
        Path::new("synthetic-d3d12"),
        PreviewSourceColorContract::automatic(ColorSpace::Rec2100Pq, DecodedVideoRange::Limited),
    )
    .expect("explicit D3D12 P010 frame must remain native");

    let PreviewDecodedFramePayload::NativeGpu(frame) = payload else {
        panic!("explicit D3D12 P010 frame must not transfer to CPU");
    };
    assert_eq!(frame.width, 3840);
    assert_eq!(frame.height, 2160);
    assert_eq!(frame.surface_format, DecodedVideoSurfaceFormat::P010);
    assert_eq!(
        frame.handle_kind(),
        DecodedGpuFrameHandleKind::D3D12Resource
    );
    let resource = frame
        .handle
        .resource::<FfmpegNativeDecodedFrameResource>()
        .expect("native frame must retain FFmpeg's D3D12 resource");
    let view = resource.d3d12_texture().expect("D3D12 ABI view");
    assert_eq!(view.fence_value(), 9);
    assert_eq!(
        plan.decision,
        PreviewHardwareDecodeDecision::GpuResidentNative
    );
    assert_eq!(plan.native_decode_fallback, None);
}

#[test]
fn native_decoded_frame_payload_requires_real_handle_and_native_surface() {
    let handle = test_native_handle(DecodedGpuFrameHandleKind::D3D11Texture2D, 7);
    let empty = PreviewNativeDecodedFrame::new(
        0,
        1080,
        handle.clone(),
        DecodedVideoSurfaceFormat::P010,
        p010_native_sampling(),
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect_err("empty native payload extent must fail closed");
    assert_eq!(
        empty,
        PreviewNativeDecodedFrameError::EmptyExtent { width: 0, height: 1080 }
    );

    let unsupported = PreviewNativeDecodedFrame::new(
        1920,
        1080,
        handle,
        DecodedVideoSurfaceFormat::Yuv420p,
        DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Bt709,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Left,
            bit_depth: 8,
        },
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect_err("planar CPU surface must not masquerade as a native GPU payload");
    assert_eq!(
        unsupported,
        PreviewNativeDecodedFrameError::UnsupportedSurfaceFormat {
            surface_format: DecodedVideoSurfaceFormat::Yuv420p
        }
    );
}

#[test]
fn native_decoded_frame_payload_requires_complete_video_sampling() {
    let handle = test_native_handle(DecodedGpuFrameHandleKind::D3D11Texture2D, 7);

    let missing_range = PreviewNativeDecodedFrame::new(
        1920,
        1080,
        handle.clone(),
        DecodedVideoSurfaceFormat::P010,
        DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Bt2020NonConstant,
            range: DecodedVideoRange::Unknown,
            chroma_location: DecodedVideoChromaLocation::Left,
            bit_depth: 10,
        },
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect_err("native payload must not guess range");
    assert_eq!(
        missing_range,
        PreviewNativeDecodedFrameError::MissingVideoRange {
            surface_format: DecodedVideoSurfaceFormat::P010
        }
    );

    let missing_chroma = PreviewNativeDecodedFrame::new(
        1920,
        1080,
        handle.clone(),
        DecodedVideoSurfaceFormat::P010,
        DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Bt2020NonConstant,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Unknown,
            bit_depth: 10,
        },
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect_err("native YCbCr payload must not guess chroma siting");
    assert_eq!(
        missing_chroma,
        PreviewNativeDecodedFrameError::MissingVideoChromaLocation {
            surface_format: DecodedVideoSurfaceFormat::P010
        }
    );

    let bit_depth_mismatch = PreviewNativeDecodedFrame::new(
        1920,
        1080,
        handle,
        DecodedVideoSurfaceFormat::P010,
        DecodedVideoSampling {
            matrix: DecodedVideoMatrix::Bt2020NonConstant,
            range: DecodedVideoRange::Limited,
            chroma_location: DecodedVideoChromaLocation::Left,
            bit_depth: 8,
        },
        PreviewDecodeDiagnostics::new(PreviewDecodePath::InProcessFfmpegCpuRgba),
    )
    .expect_err("P010 native payload must require 10-bit sampling");
    assert_eq!(
        bit_depth_mismatch,
        PreviewNativeDecodedFrameError::BitDepthMismatch {
            surface_format: DecodedVideoSurfaceFormat::P010,
            expected: 10,
            actual: 8,
        }
    );
}

fn p010_native_sampling() -> DecodedVideoSampling {
    DecodedVideoSampling {
        matrix: DecodedVideoMatrix::Bt2020NonConstant,
        range: DecodedVideoRange::Limited,
        chroma_location: DecodedVideoChromaLocation::TopLeft,
        bit_depth: 10,
    }
}

#[test]
fn cancellable_preview_decode_returns_canceled_before_opening_missing_file() {
    let path = PathBuf::from("E:/definitely-missing/canceled-preview.mov");
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::ZERO,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_max_size(Some(320), Some(180));
    let outcome = decode_preview_frame_cancellable(request, || true)
        .expect("canceled decode should not fail missing media");

    assert_eq!(
        match outcome {
            PreviewDecodeOutcome::Canceled(cancellation) => cancellation,
            other => panic!("expected cancellation, got {other:?}"),
        },
        PreviewDecodeCancellation::cooperative(
            PreviewDecodeCancellationCheckpoint::BeforeInputOpen,
        )
    );
}

#[test]
fn format_interrupt_callback_uses_only_the_active_request_probe() {
    let observer = PreviewDecodeExecutionObserver::new();
    let state = Arc::new(PreviewDecodeInterruptState::with_execution_observer(
        observer.clone(),
    ));
    let opaque = Arc::as_ptr(&state).cast_mut().cast::<c_void>();
    assert_eq!(unsafe { preview_decode_interrupt_callback(opaque) }, 0);

    let guard = state.install(Arc::new(|| true));
    assert_eq!(unsafe { preview_decode_interrupt_callback(opaque) }, 1);
    drop(guard);

    assert_eq!(unsafe { preview_decode_interrupt_callback(opaque) }, 0);
    let progress = observer.snapshot();
    assert_eq!(progress.interrupt_poll_sequence, 3);
    assert_eq!(progress.interrupt_cancel_sequence, 1);
    assert_eq!(progress.interrupt_last_cancel_request_sequence, 0);
}

#[test]
fn external_decode_precancel_rejects_before_process_creation() {
    let mut command = Command::new("mondrian-external-decode-must-not-spawn-missing-program");
    command.arg("--version").stdout(Stdio::piped()).stderr(Stdio::piped());

    let outcome = run_external_decode_command_cancellable(&mut command, 4 * 1024, &|| true)
        .expect("pre-cancellation must finish without starting a process");

    assert!(outcome.is_none());
}

#[test]
fn playback_session_drains_reordered_frames_between_sequential_requests() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-bframes.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    clear_thread_local_preview_decode_session();

    let mut decoded_pixels = Vec::new();
    for index in 5..20 {
        let request = covering_decode_request(
            path.as_path(),
            TimelineTime::new(i64::from(index), 25).expect("exact source time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(Some(64), Some(64));
        let outcome = decode_preview_frame_cancellable(request, || false)
            .expect("sequential B-frame playback request must decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU playback fixture must return an RGBA frame");
        };
        if index > 5 {
            let expected = if frame.diagnostics.path == PreviewDecodePath::PlaybackSessionRingHit {
                PreviewDecodeSessionDisposition::BypassedCache
            } else {
                PreviewDecodeSessionDisposition::Reused
            };
            assert_eq!(frame.diagnostics.session_disposition, expected);
        }
        decoded_pixels.push(frame.rgba().to_vec());
    }

    assert!(
        decoded_pixels.windows(2).any(|frames| frames[0] != frames[1]),
        "the moving fixture must produce distinct decoded frames"
    );
    clear_thread_local_preview_decode_session();
}

#[test]
fn playback_sessions_preserve_source_locality_across_composited_sources() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let base = root.path().join("base.mp4");
    let overlay = root.path().join("overlay.mp4");
    std::fs::write(&base, FIXTURE).expect("write base H.264 fixture");
    std::fs::write(&overlay, FIXTURE).expect("write overlay H.264 fixture");
    let mut context = PreviewDecodeSessionContext::new();

    for (index, (path, frame_index)) in
        [(&base, 5_i64), (&overlay, 5_i64), (&base, 6_i64)].into_iter().enumerate()
    {
        let request = covering_decode_request(
            path,
            TimelineTime::new(frame_index, 25).expect("exact source time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(Some(64), Some(64))
        .with_fingerprint(MediaFileFingerprint::capture(path));
        let outcome = context
            .decode_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("source-local playback frame must decode: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("software playback fixture must return an RGBA frame");
        };
        let expected = if index < 2 {
            PreviewDecodeSessionDisposition::Opened
        } else if frame.diagnostics.path == PreviewDecodePath::PlaybackSessionRingHit {
            PreviewDecodeSessionDisposition::BypassedCache
        } else {
            PreviewDecodeSessionDisposition::Reused
        };
        assert_eq!(frame.diagnostics.session_disposition, expected);
    }

    assert_eq!(context.resident_session_count(), 2);
    context.clear();
    assert_eq!(context.resident_session_count(), 0);
}

#[test]
#[ignore = "requires real HEVC and still-image fixtures in MONDRIAN_SESSION_VIDEO_FIXTURE and MONDRIAN_SESSION_STILL_FIXTURE"]
fn playback_video_still_video_retains_separate_sessions_and_clears_both() {
    let video = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_SESSION_VIDEO_FIXTURE").expect("explicit real video fixture"),
    );
    let still = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_SESSION_STILL_FIXTURE")
            .expect("explicit real still-image fixture"),
    );
    assert!(
        video.is_file() && still.is_file(),
        "both fixtures must exist before decoding"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut context = PreviewDecodeSessionContext::new();
    for (index, path, is_still) in [(0, &video, false), (1, &still, true), (2, &video, false)] {
        let source = PreviewDecodeSource::from_frozen_cpu_stream(
            path.as_path(),
            MediaFileFingerprint::capture(path),
            0,
            mondrian_core::Resolution {
                width: 3840,
                height: if is_still { 3000 } else { 2160 },
            },
        )
        .expect("admit fixture identity");
        let source = if is_still {
            source.with_still_image_source()
        } else {
            source
        };
        let key = super::PreviewDecodeKey::new(
            source,
            SourceSampleTarget::covering(if index == 2 {
                TimelineTime::new(1, 24).expect("next 24 fps source frame")
            } else {
                TimelineTime::ZERO
            }),
            PreviewDecodeRepresentation::NativeCpu,
            PreviewSourceColorContract::automatic(
                if is_still {
                    ColorSpace::Srgb
                } else {
                    ColorSpace::Rec2100Pq
                },
                if is_still {
                    DecodedVideoRange::Full
                } else {
                    DecodedVideoRange::Limited
                },
            ),
        )
        .expect("fixture decode key");
        let request = PreviewDecodeRequest::from_key(&key, PreviewDecodeAccessMode::PlaybackCursor)
            .with_max_size(Some(64), Some(64));
        let outcome = context
            .decode_cancellable(request, move || std::time::Instant::now() >= deadline)
            .expect("decode within the single original deadline");
        let diagnostics = match &outcome {
            PreviewDecodeOutcome::Frame(frame) if is_still => {
                assert_eq!(
                    frame.rgba().len(),
                    frame.width as usize * frame.height as usize * 4
                );
                &frame.diagnostics
            }
            PreviewDecodeOutcome::Unorm16Frame(frame) if !is_still => {
                assert_eq!(
                    frame.rgba().len(),
                    frame.width as usize * frame.height as usize * 4
                );
                assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 10);
                &frame.diagnostics
            }
            _ => panic!("CPU fixture must preserve its source precision and produce actual pixels"),
        };
        assert_eq!(
            diagnostics.access_mode,
            PreviewDecodeAccessMode::PlaybackCursor
        );
        assert_eq!(
            diagnostics.session_disposition,
            if index < 2 {
                PreviewDecodeSessionDisposition::Opened
            } else if diagnostics.path == PreviewDecodePath::PlaybackSessionRingHit {
                PreviewDecodeSessionDisposition::BypassedCache
            } else {
                PreviewDecodeSessionDisposition::Reused
            }
        );
        assert_eq!(
            context.resident_session_count(),
            if index == 0 { 1 } else { 2 }
        );
        assert!(std::time::Instant::now() < deadline);
        drop(outcome);
    }
    context.clear();
    assert_eq!(context.resident_session_count(), 0);
    assert!(context.native_outputs_released());
}

#[test]
fn playback_session_reuses_decoder_across_adaptive_output_geometry() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-adaptive-output.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let mut context = PreviewDecodeSessionContext::new();
    let fingerprint = MediaFileFingerprint::capture(&path);

    for (request_index, (frame_index, extent)) in
        [(5, 64), (6, 32), (7, 64)].into_iter().enumerate()
    {
        let request = covering_decode_request(
            path.as_path(),
            TimelineTime::new(frame_index, 25).expect("exact source time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(Some(extent), Some(extent))
        .with_fingerprint(fingerprint);
        let outcome = context
            .decode_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("adaptive frame {frame_index} must decode: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("software playback fixture must return an RGBA frame");
        };
        assert_eq!((frame.width, frame.height), (extent, extent));
        assert_eq!(
            frame.diagnostics.session_disposition,
            if request_index == 0 {
                PreviewDecodeSessionDisposition::Opened
            } else {
                PreviewDecodeSessionDisposition::Reused
            },
            "output-only scale changes must not reopen the source decoder"
        );
    }
}

#[test]
fn reverse_playback_replays_the_bounded_decoded_gop_tail_without_reseeking() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-reverse-window.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let mut context = PreviewDecodeSessionContext::new();
    let fingerprint = MediaFileFingerprint::capture(&path);

    for (request_index, frame_index) in [12, 11, 10].into_iter().enumerate() {
        let request = covering_decode_request(
            path.as_path(),
            TimelineTime::new(frame_index, 25).expect("exact source time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(Some(64), Some(64))
        .with_fingerprint(fingerprint)
        .with_adaptive_hints(PreviewDecodeAdaptiveHints {
            playback_direction: crate::preview::PreviewPlaybackDirection::Reverse,
            ..PreviewDecodeAdaptiveHints::default()
        });
        let outcome = context
            .decode_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("reverse frame {frame_index} must decode: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("software reverse fixture must return an RGBA frame");
        };
        assert_eq!(frame.diagnostics.requested_pts, Some(frame_index * 1_024));
        assert_eq!(frame.diagnostics.selected_pts, Some(frame_index * 1_024));
        if request_index > 0 {
            assert!(!frame.diagnostics.seek_performed);
            assert_eq!(
                frame.diagnostics.decoded_frame_count, 0,
                "adjacent reverse frames must replay the retained GOP tail"
            );
            assert_eq!(
                frame.diagnostics.session_disposition,
                PreviewDecodeSessionDisposition::Reused
            );
        }
    }
}

#[test]
fn exact_random_access_decodes_stream_start_with_negative_dts_preroll() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-bframes-start.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let mut context = PreviewDecodeSessionContext::new();
    let fingerprint = MediaFileFingerprint::capture(&path);
    for frame_index in [0, 1] {
        let request = covering_decode_request(
            path.as_path(),
            TimelineTime::new(frame_index, 25).expect("exact source time"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        )
        .with_max_size(Some(16), Some(16))
        .with_video_stream_index(0)
        .with_fingerprint(fingerprint);

        let outcome = context
            .decode_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("exact frame {frame_index} must decode: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU exact fixture must return an RGBA frame");
        };
        assert_eq!(frame.diagnostics.requested_pts, Some(frame_index * 1_024));
        assert_eq!(frame.diagnostics.selected_pts, Some(frame_index * 1_024));
        assert!(!frame.diagnostics.temporal_approximation);
        assert_eq!(
            frame.diagnostics.session_disposition,
            if frame_index > 0 {
                PreviewDecodeSessionDisposition::Reused
            } else {
                PreviewDecodeSessionDisposition::Opened
            }
        );
    }
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_worker_reuses_each_access_mode_session_across_requests() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("isolated-h264-bframes.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::new(8, 25).expect("exact source time"),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_max_size(Some(64), Some(64));

    let outcome = context.decode_cancellable(request, || false).expect("isolated exact decode");
    let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
        panic!("software exact decode must return an RGBA frame");
    };
    assert_eq!((frame.width, frame.height), (64, 64));
    assert!(frame.diagnostics.seek_performed);

    let second_request = covering_decode_request(
        path.as_path(),
        TimelineTime::new(2, 25).expect("second exact source time"),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_max_size(Some(64), Some(64));
    let second_outcome = context
        .decode_cancellable(second_request, || false)
        .expect("second isolated exact decode");
    let PreviewDecodeOutcome::FloatFrame(second_frame) = second_outcome else {
        panic!("second software exact decode must return an RGBA frame");
    };
    assert_eq!((second_frame.width, second_frame.height), (64, 64));
    assert!(second_frame.diagnostics.seek_performed);
    assert_eq!(
        second_frame.diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Reused,
        "isolated demux and codec state must be reused across exact requests"
    );
    for (access_mode, first_frame, second_frame) in [
        (PreviewDecodeAccessMode::ScrubCursor, 12, 13),
        (PreviewDecodeAccessMode::PlaybackCursor, 5, 6),
    ] {
        for (request_index, frame_index) in [first_frame, second_frame].into_iter().enumerate() {
            let request = covering_decode_request(
                path.as_path(),
                TimelineTime::new(frame_index, 25).expect("source time"),
                access_mode,
                test_source_color(),
            )
            .with_max_size(Some(64), Some(64));
            let outcome = context
                .decode_cancellable(request, || false)
                .expect("isolated access-mode decode");
            let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
                panic!("software access-mode decode must return an RGBA frame");
            };
            if request_index == 1 {
                let expected =
                    if frame.diagnostics.path == PreviewDecodePath::PlaybackSessionRingHit {
                        PreviewDecodeSessionDisposition::BypassedCache
                    } else {
                        PreviewDecodeSessionDisposition::Reused
                    };
                assert_eq!(
                    frame.diagnostics.session_disposition, expected,
                    "{access_mode:?} must reuse its isolated demux/codec session"
                );
            }
        }
    }
    context.clear();
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 2);
    assert_eq!(evidence.ready_sessions, 2);
    assert!(
        (1..=2).contains(&evidence.cross_request_reused_sessions),
        "a reused codec may satisfy the next request from buffered frames without issuing a demux command"
    );
    assert!(evidence.completed_seeks >= 4);
    assert!(evidence.completed_reads > evidence.session_launches);
    assert!(evidence.packet_responses > 0);
    assert_eq!(evidence.clean_closes, 2);
    assert_eq!(evidence.reaped_sessions(), evidence.session_launches);
    assert_eq!(evidence.active_sessions, 0);
    assert_eq!(evidence.failure_terminations, 0);
    assert_eq!(evidence.forced_close_terminations, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_survives_codec_family_retirement_until_full_clear() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("family-retirement-h264.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic fixture");
    let fingerprint = MediaFileFingerprint::capture(&path);
    // Cancellation before the first packet must preserve the initial decode
    // prefix across codec retirement, including its negative-DTS preroll.
    {
        let (bootstrap, observer) =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker.clone());
        let mut context = bootstrap.build();
        let request = covering_decode_request(
            &path,
            TimelineTime::ZERO,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        )
        .with_fingerprint(fingerprint)
        .with_video_stream_index(0)
        .with_max_size(Some(64), Some(64));
        let cancellation_observer = observer.clone();
        let outcome = context
            .decode_cancellable(request, move || {
                cancellation_observer.snapshot().stage == PreviewDecodeExecutionStage::CacheLookup
            })
            .expect("cancel before consuming the packet prefix");
        let PreviewDecodeOutcome::Canceled(cancellation) = outcome else {
            panic!("origin request must cancel before its first packet");
        };
        assert_eq!(
            cancellation.source,
            PreviewDecodeCancellationSource::CooperativeCheckpoint,
        );
        assert_eq!(observer.snapshot().isolated_demux.completed_reads, 0);
        context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
        assert_eq!(context.resident_session_count(), 0);
        let request = PreviewDecodeRequest {
            access_mode: PreviewDecodeAccessMode::PlaybackCursor,
            ..request
        };
        let outcome = context.decode_cancellable(request, || false).expect("origin retry");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU fixture must return the exact origin frame");
        };
        assert_eq!(frame.diagnostics.selected_pts, Some(0));
        assert!(!frame.diagnostics.temporal_approximation);
        assert!(
            !frame.diagnostics.seek_performed,
            "an untouched packet source must retain its initial decode prefix"
        );
        drop(frame);
        context.clear();
        let evidence = observer.snapshot().isolated_demux;
        assert!(evidence.completed_reads > 0);
        assert_eq!(evidence.completed_seeks, 0);
        assert_eq!(evidence.session_launches, 1);
        assert_eq!(evidence.reaped_sessions(), evidence.session_launches);
        assert_eq!(evidence.active_sessions, 0);
        assert_eq!(evidence.failure_terminations, 0);
    }
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    for (mode, frame_index) in [
        (PreviewDecodeAccessMode::RandomAccessStillFrame, 8),
        // A retained cursor has consumed packets, a reopened input has not.
        (PreviewDecodeAccessMode::PlaybackCursor, 0),
        (PreviewDecodeAccessMode::PlaybackCursor, 2),
    ] {
        let request = covering_decode_request(
            &path,
            TimelineTime::new(frame_index, 25).expect("exact time"),
            mode,
            test_source_color(),
        )
        .with_fingerprint(fingerprint)
        .with_video_stream_index(0)
        .with_max_size(Some(64), Some(64));
        let outcome = context.decode_cancellable(request, || false).expect("decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU fixture must return an RGBA frame");
        };
        assert_eq!(frame.diagnostics.selected_pts, Some(frame_index * 1_024));
        if mode == PreviewDecodeAccessMode::PlaybackCursor && frame_index == 0 {
            // A freshly opened source owns the untouched origin prefix.
            assert_eq!(frame.diagnostics.seek_performed, !cfg!(windows));
        }
        drop(frame);
        if mode == PreviewDecodeAccessMode::RandomAccessStillFrame {
            context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
            assert_eq!(context.resident_session_count(), 0, "old codec must retire");
        }
    }
    context.clear();
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(
        evidence.active_sessions, 0,
        "full clear consumes every child"
    );
    assert_eq!(evidence.reaped_sessions(), evidence.session_launches);
    assert_eq!(evidence.failure_terminations, 0);
    assert_eq!(
        evidence.session_launches, 1,
        "family transition must obey the platform source-handle lifetime"
    );
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_release_reprobes_original_input_and_rejects_a_replacement() {
    use super::demux_process::{
        IsolatedDemuxOpenError, IsolatedDemuxRead, IsolatedDemuxSession, PreviewDemuxWorkerConfig,
    };
    use super::demux_protocol::DemuxOpenPhase;
    use super::execution_progress::PreviewDecodeExecutionObserver;

    let worker = PathBuf::from(std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH").unwrap());
    let observer = PreviewDecodeExecutionObserver::new();
    let config = PreviewDemuxWorkerConfig::new(worker, observer.clone());
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("original.mp4");
    let fixture = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    std::fs::write(&path, fixture).unwrap();
    let original = MediaFileFingerprint::capture(&path);
    assert!(original.authorizes_reuse());
    let open = || {
        IsolatedDemuxSession::open(&config, &path, original, Some(0), &|| false, &mut |_| {})
            .unwrap()
            .source
    };
    let mut worker = open();
    let mut first = None;
    for _ in 0..3 {
        let IsolatedDemuxRead::Packet(packet) = worker.read_next(&|| false).unwrap() else {
            panic!("expected the initial packet");
        };
        let bytes = packet.data().unwrap();
        assert!(!bytes.is_empty());
        let prefix = (packet.pts(), packet.dts(), bytes.to_vec());
        assert_eq!(first.get_or_insert_with(|| prefix.clone()), &prefix);
        let idle = Box::new(worker).release_input().unwrap();
        let mut phases = Vec::new();
        worker = idle.reopen(Some(0), &|| false, &mut |phase| phases.push(phase)).unwrap().source;
        assert_eq!(
            phases,
            [DemuxOpenPhase::InputOpen, DemuxOpenPhase::StreamInfo]
        );
    }
    let idle = Box::new(worker).release_input().unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = idle.reopen(
        Some(0),
        &|| cancel.load(std::sync::atomic::Ordering::Relaxed),
        &mut |phase| {
            if phase == DemuxOpenPhase::StreamInfo {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        },
    );
    assert!(matches!(result, Err(IsolatedDemuxOpenError::Canceled)));
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 1);
    assert_eq!(evidence.ready_sessions, 1);
    assert_eq!(evidence.cancellation_terminations, 1);
    assert_eq!(evidence.active_sessions, 0);

    let idle = Box::new(open()).release_input().unwrap();
    let replacement = root.path().join("replacement.mp4");
    std::fs::write(&replacement, fixture).unwrap();
    std::fs::rename(replacement, &path).expect("released source must be replaceable");
    assert_ne!(MediaFileFingerprint::capture(&path), original);
    let failed = idle.reopen(Some(0), &|| false, &mut |_| {});
    assert!(matches!(failed, Err(IsolatedDemuxOpenError::Failed(reason))
        if reason.contains("source revision changed")));
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 2);
    assert_eq!(evidence.reaped_sessions(), 2);
    assert_eq!(evidence.active_sessions, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_retired_demux_invalidates_revision_and_closes_without_live_codecs() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("retired-revision.mp4");
    std::fs::write(&path, FIXTURE).expect("write fixture");
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    let original = MediaFileFingerprint::capture(&path);
    for revision in 0..2 {
        if revision == 1 {
            // Replace the file identity as well as its length. Windows family
            // retirement must release the old handle; retained sources on other
            // platforms must reject the stale fingerprint on the next request.
            let replacement = root.path().join("replacement.mp4");
            let mut bytes = FIXTURE.to_vec();
            bytes.extend_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
            std::fs::write(&replacement, bytes).expect("write replacement");
            std::fs::rename(&replacement, &path).expect("replace source");
            assert_ne!(MediaFileFingerprint::capture(&path), original);
        }
        let request = covering_decode_request(
            &path,
            TimelineTime::new(8, 25).expect("exact time"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        )
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_video_stream_index(0)
        .with_max_size(Some(64), Some(64));
        let outcome = context.decode_cancellable(request, || false).expect("decode revision");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU fixture must return a frame");
        };
        assert_eq!(frame.diagnostics.selected_pts, Some(8 * 1_024));
        drop(frame);
        context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
        assert_eq!(context.resident_session_count(), 0);
        let evidence = observer.snapshot().isolated_demux;
        assert_eq!(evidence.session_launches, revision + 1);
        assert_eq!(evidence.active_sessions, 1);
        assert_eq!(evidence.ready_sessions, revision + 1);
        assert_eq!(evidence.reaped_sessions(), revision);
    }
    // No live codecs remain here; clear must still consume the idle child.
    context.clear();
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.active_sessions, 0);
    assert_eq!(evidence.reaped_sessions(), 2);
    assert_eq!(evidence.clean_closes, 2);
    assert_eq!(evidence.failure_terminations, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_retired_demux_cancellation_reaps_before_retry() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("retired-cancel.mp4");
    std::fs::write(&path, FIXTURE).expect("write fixture");
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    for (attempt, mode) in [
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        PreviewDecodeAccessMode::PlaybackCursor,
        PreviewDecodeAccessMode::PlaybackCursor,
    ]
    .into_iter()
    .enumerate()
    {
        let request = covering_decode_request(
            &path,
            TimelineTime::new(8, 25).expect("exact time"),
            mode,
            test_source_color(),
        )
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_video_stream_index(0)
        .with_max_size(Some(64), Some(64));
        let cancellation_observer = observer.clone();
        let outcome = context
            .decode_cancellable(request, move || {
                attempt == 1
                    && cancellation_observer.snapshot().stage == PreviewDecodeExecutionStage::Seek
            })
            .expect("decode or cooperative cancellation");
        if attempt == 1 {
            let PreviewDecodeOutcome::Canceled(cancellation) = outcome else {
                panic!("reused source seek must cancel");
            };
            assert_eq!(
                cancellation.source,
                PreviewDecodeCancellationSource::IsolatedDemuxTermination
            );
            let evidence = observer.snapshot().isolated_demux;
            assert_eq!(evidence.session_launches, 1, "cancel the active process");
            assert_eq!(evidence.active_sessions, 0);
            assert_eq!(evidence.reaped_sessions(), 1);
        } else {
            let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
                panic!("initial decode and retry must return exact frames");
            };
            assert_eq!(
                frame.diagnostics.selected_pts,
                Some(8 * 1_024),
                "attempt={attempt}, diagnostics={:?}",
                frame.diagnostics
            );
            drop(frame);
        }
        if attempt == 0 {
            context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
        }
    }
    context.clear();
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(
        evidence.session_launches, 2,
        "retry requires a fresh process"
    );
    assert_eq!(evidence.cancellation_terminations, 1);
    assert_eq!(evidence.active_sessions, 0);
    assert_eq!(evidence.reaped_sessions(), 2);
    assert_eq!(evidence.failure_terminations, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_retired_demux_sources_obey_reduced_worker_residency() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    for index in 0..7 {
        if index == 4 {
            context.worker_resources().reconfigure_session_residency(
                crate::PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(1, 1),
            );
        }
        let path = root.path().join(format!("source-{index}.mp4"));
        std::fs::write(&path, FIXTURE).expect("write distinct source");
        let request = covering_decode_request(
            &path,
            TimelineTime::new(8, 25).expect("exact time"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        )
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_max_size(Some(64), Some(64));
        let outcome = context.decode_cancellable(request, || false).expect("decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("CPU fixture must return a frame");
        };
        drop(frame);
        if index >= 4 {
            // A worker with its input released still occupies a source slot.
            assert_eq!(observer.snapshot().isolated_demux.active_sessions, 3);
        }
        context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
        assert_eq!(context.resident_session_count(), 0);
        if index >= 4 {
            assert_eq!(observer.snapshot().isolated_demux.active_sessions, 3);
        }
    }
    context.clear();
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 7);
    assert_eq!(evidence.active_sessions, 0);
    assert_eq!(evidence.reaped_sessions(), 7);
    assert_eq!(evidence.clean_closes, 7);
    assert_eq!(evidence.failure_terminations, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_worker_cancellation_terminates_the_packet_source() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("isolated-cancel-h264-bframes.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::new(8, 25).expect("exact source time"),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    );
    let started = Instant::now();
    let cancellation_observer = observer.clone();

    let outcome = context
        .decode_cancellable(request, move || {
            cancellation_observer.snapshot().stage == PreviewDecodeExecutionStage::InputOpen
        })
        .expect("isolated cancellation outcome");
    let PreviewDecodeOutcome::Canceled(cancellation) = outcome else {
        panic!("deadline must cancel isolated exact decode");
    };
    assert_eq!(
        cancellation.source,
        PreviewDecodeCancellationSource::IsolatedDemuxTermination
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 1);
    assert_eq!(evidence.cancellation_terminations, 1);
    assert_eq!(evidence.reaped_sessions(), 1);
    assert_eq!(evidence.active_sessions, 0);
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_worker_attributes_stream_info_seek_and_packet_read_cancellation() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");

    for (name, stage, checkpoint) in [
        (
            "stream-info",
            PreviewDecodeExecutionStage::StreamInfo,
            PreviewDecodeCancellationCheckpoint::StreamInfo,
        ),
        (
            "seek",
            PreviewDecodeExecutionStage::Seek,
            PreviewDecodeCancellationCheckpoint::Seek,
        ),
        (
            "packet-read",
            PreviewDecodeExecutionStage::PacketRead,
            PreviewDecodeCancellationCheckpoint::PacketRead,
        ),
    ] {
        let path = root.path().join(format!("isolated-{name}.mp4"));
        std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
        let (bootstrap, observer) =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker.clone());
        let mut context = bootstrap.build();
        let request = covering_decode_request(
            path.as_path(),
            TimelineTime::new(8, 25).expect("exact source time"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        );
        let cancellation_observer = observer.clone();
        let outcome = context
            .decode_cancellable(request, move || {
                cancellation_observer.snapshot().stage == stage
            })
            .expect("isolated stage cancellation outcome");
        let PreviewDecodeOutcome::Canceled(cancellation) = outcome else {
            panic!("{name} checkpoint must cancel isolated decode");
        };
        assert_eq!(cancellation.checkpoint, checkpoint);
        assert_eq!(
            cancellation.source,
            PreviewDecodeCancellationSource::IsolatedDemuxTermination
        );
        let evidence = observer.snapshot().isolated_demux;
        assert_eq!(evidence.session_launches, 1);
        assert_eq!(evidence.cancellation_terminations, 1);
        assert_eq!(evidence.reaped_sessions(), 1);
        assert_eq!(evidence.active_sessions, 0);
    }
}

#[test]
#[ignore = "requires packaged mondrian executable via MONDRIAN_PREVIEW_DEMUX_WORKER_PATH"]
fn isolated_demux_worker_rejects_stale_source_revision_before_publication() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
        .map(PathBuf::from)
        .expect("set MONDRIAN_PREVIEW_DEMUX_WORKER_PATH");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("isolated-stale-revision.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let mut stale_revision = MediaFileFingerprint::capture(&path);
    stale_revision.len = stale_revision.len.map(|length| length.saturating_add(1));
    let (bootstrap, observer) =
        PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
    let mut context = bootstrap.build();
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::new(8, 25).expect("exact source time"),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_fingerprint(stale_revision);

    let error = context
        .decode_cancellable(request, || false)
        .expect_err("stale source revision must fail before packet publication");
    assert!(matches!(
        error,
        MondrianError::MediaSourceRevisionChanged { .. }
    ));
    let evidence = observer.snapshot().isolated_demux;
    assert_eq!(evidence.session_launches, 0);
    assert_eq!(evidence.failure_terminations, 0);
    assert_eq!(evidence.reaped_sessions(), 0);
    assert_eq!(evidence.active_sessions, 0);
}

#[test]
fn preview_decode_rejects_replaced_source_against_caller_revision() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("replaced-before-preview-open.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let admitted = MediaFileFingerprint::capture(&path);
    let replacement = root.path().join("same-length-replacement.mp4");
    std::fs::write(&replacement, FIXTURE).expect("write same-length replacement");
    std::fs::remove_file(&path).expect("unlink admitted source");
    std::fs::rename(&replacement, &path).expect("install same-length replacement");
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::ZERO,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_fingerprint(admitted);

    let error = decode_preview_frame_cancellable(request, || false)
        .expect_err("replaced source must fail before Preview input publication");
    let MondrianError::MediaSourceRevisionChanged { path: rejected_path, expected, actual } = error
    else {
        panic!("expected typed source-revision failure");
    };
    assert_eq!(rejected_path, path.display().to_string());
    assert_eq!(*expected, admitted);
    assert_ne!(*actual, admitted);
    assert!(actual.authorizes_reuse());
    assert_eq!(actual.len, admitted.len);
}

#[test]
fn preview_decode_revalidates_revision_after_frame_materialization() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("replaced-before-result-publication.mov");
    std::fs::write(&path, b"old-frame").expect("write admitted source");
    let admitted = MediaFileFingerprint::capture(&path);
    let replacement = root.path().join("same-length-result-replacement.mov");
    std::fs::write(&replacement, b"new-frame").expect("write same-length replacement");
    std::fs::remove_file(&path).expect("unlink admitted source");
    std::fs::rename(&replacement, &path).expect("install same-length replacement");
    let frame = RgbaFrame::new(
        1,
        1,
        vec![0, 0, 0, 255],
        DecodedRgbaFrameContract::source_rgb(
            test_source_color(),
            DecodedVideoMatrix::Bt709,
            DecodedVideoRange::Limited,
        ),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    );
    let opened_frame =
        frame.clone().with_session_disposition(PreviewDecodeSessionDisposition::Opened);

    let error =
        finalize_preview_decode_outcome(&path, admitted, PreviewDecodeOutcome::Frame(opened_frame))
            .expect_err("post-materialization replacement must fail before result publication");
    assert!(matches!(
        error,
        MondrianError::MediaSourceRevisionChanged { .. }
    ));
}

#[test]
fn finalizer_skips_filesystem_revalidation_for_reused_session_frames() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("reused-session-frame.mov");
    std::fs::write(&path, b"stable-source").expect("write stable source");
    let fingerprint = MediaFileFingerprint::capture(&path);
    let frame = RgbaFrame::new(
        1,
        1,
        vec![0, 0, 0, 255],
        DecodedRgbaFrameContract::source_rgb(
            test_source_color(),
            DecodedVideoMatrix::Bt709,
            DecodedVideoRange::Limited,
        ),
        PreviewDecodePath::InProcessFfmpegCpuRgba,
    )
    .with_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame)
    .with_temporal_selection(118, Some(DecodedTemporalExtent::from_duration(100, 20)))
    .with_session_disposition(PreviewDecodeSessionDisposition::Reused);

    let outcome =
        finalize_preview_decode_outcome(&path, fingerprint, PreviewDecodeOutcome::Frame(frame))
            .expect("reused-session frames skip the post-decode filesystem revalidation");
    assert!(matches!(outcome, PreviewDecodeOutcome::Frame(_)));
}

#[test]
fn finalizer_rejects_exact_frames_without_proven_temporal_selection() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("unproven-external-still.mov");
    std::fs::write(&path, b"stable-source").expect("write stable source");
    let fingerprint = MediaFileFingerprint::capture(&path);
    let frame = RgbaFrame::new(
        1,
        1,
        vec![0, 0, 0, 255],
        test_rgba_contract(),
        PreviewDecodePath::ExternalFfmpegCpuRgba,
    )
    .with_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame);

    assert!(
        !external_exact_frame_is_publishable(&path, &frame)
            .expect("unproven external output should be discarded, not fail fallback"),
        "external rawvideo without PTS/extent must continue to the in-process exact decoder"
    );

    let error =
        finalize_preview_decode_outcome(&path, fingerprint, PreviewDecodeOutcome::Frame(frame))
            .expect_err("an exact backend without PTS/extent evidence must fail closed");
    assert!(matches!(
        error,
        MondrianError::DecodeTemporalMismatch { requested_pts: None, selected_pts: None, .. }
    ));
}

#[test]
fn finalizer_accepts_exact_interval_coverage_and_rejects_a_true_gap() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("temporal-contract.mov");
    std::fs::write(&path, b"stable-source").expect("write stable source");
    let fingerprint = MediaFileFingerprint::capture(&path);
    let frame = || {
        RgbaFrame::new(
            1,
            1,
            vec![0, 0, 0, 255],
            test_rgba_contract(),
            PreviewDecodePath::InProcessFfmpegCpuRgba,
        )
        .with_access_mode(PreviewDecodeAccessMode::RandomAccessStillFrame)
    };

    let covered =
        frame().with_temporal_selection(118, Some(DecodedTemporalExtent::from_duration(100, 20)));
    finalize_preview_decode_outcome(&path, fingerprint, PreviewDecodeOutcome::Frame(covered))
        .expect("an interior point in [start, end) is exact");

    let gap =
        frame().with_temporal_selection(118, Some(DecodedTemporalExtent::from_duration(100, 5)));
    let error =
        finalize_preview_decode_outcome(&path, fingerprint, PreviewDecodeOutcome::Frame(gap))
            .expect_err("an exact request in a true presentation gap must fail closed");
    assert!(matches!(
        error,
        MondrianError::DecodeTemporalMismatch {
            requested_pts: Some(118),
            selected_pts: Some(100),
            selected_duration_pts: Some(5),
            ..
        }
    ));
}

#[test]
fn canceled_codec_work_forces_seek_before_session_reuse() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-cancel-recovery.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let fingerprint = MediaFileFingerprint::capture(&path);
    let mut context = PreviewDecodeSessionContext::new();
    let request = |frame| {
        covering_decode_request(
            path.as_path(),
            TimelineTime::new(frame, 25).expect("exact source time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_fingerprint(fingerprint)
        .with_max_size(Some(64), Some(64))
        // Native-preferred requests bypass both CPU cache layers, keeping the
        // cancellation probe on the session/codec path even on CPU fallback.
        .with_hardware_decode_request(PreviewHardwareDecodeRequest::PreferGpuResident)
    };

    let initial = context
        .decode_cancellable(request(5), || false)
        .expect("initial playback frame");
    assert!(!matches!(initial, PreviewDecodeOutcome::Canceled(_)));
    drop(initial);

    let mut codec_cancellation = None;
    for cancel_after in 1..=64 {
        let checks = Arc::new(AtomicUsize::new(0));
        let probe_checks = Arc::clone(&checks);
        let outcome = context
            .decode_cancellable(request(8), move || {
                probe_checks.fetch_add(1, Ordering::AcqRel) >= cancel_after
            })
            .expect("cancellable playback frame");
        if let PreviewDecodeOutcome::Canceled(cancellation) = outcome
            && cancellation.checkpoint == PreviewDecodeCancellationCheckpoint::Codec
        {
            codec_cancellation = Some(cancellation);
            break;
        }
    }
    assert!(
        codec_cancellation.is_some(),
        "test probe must reach a codec-phase cancellation"
    );
    let codec_cancellation = codec_cancellation.expect("codec cancellation evidence");
    assert_eq!(
        codec_cancellation.session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert_eq!(codec_cancellation.session_open_us, 0);

    let recovered = context
        .decode_cancellable(request(9), || false)
        .expect("playback frame after cancellation");
    let diagnostics = match recovered {
        PreviewDecodeOutcome::Frame(frame) => frame.diagnostics,
        PreviewDecodeOutcome::FloatFrame(frame) => frame.diagnostics,
        PreviewDecodeOutcome::Unorm16Frame(frame) => frame.diagnostics,
        PreviewDecodeOutcome::CpuYuvFrame(frame) => frame.diagnostics,
        PreviewDecodeOutcome::NativeGpuFrame(frame) => frame.diagnostics,
        PreviewDecodeOutcome::Canceled(cancellation) => {
            panic!("recovery decode unexpectedly canceled: {cancellation:?}")
        }
    };
    assert_eq!(
        diagnostics.session_disposition,
        PreviewDecodeSessionDisposition::Reused
    );
    assert!(
        diagnostics.seek_performed,
        "a canceled codec position must never continue as forward-reusable state"
    );
}

#[test]
fn preview_file_fingerprint_changes_when_file_is_replaced() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("proxy.mp4");
    std::fs::write(&path, b"old").expect("old");
    let first = MediaFileFingerprint::capture(&path);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&path, b"new proxy bytes").expect("new");
    let second = MediaFileFingerprint::capture(&path);

    assert_ne!(first, second);
}

#[test]
fn incomplete_preview_fingerprint_never_authorizes_residency_reuse() {
    let fingerprint = MediaFileFingerprint::default();
    assert!(!fingerprint.authorizes_reuse());
}

fn test_packet(pts: Option<i64>, dts: Option<i64>, key: bool) -> ffmpeg::Packet {
    let mut packet = ffmpeg::Packet::empty();
    packet.set_pts(pts);
    packet.set_dts(dts);
    if key {
        packet.set_flags(ffmpeg::codec::packet::Flags::KEY);
    }
    packet
}

#[test]
#[ignore = "manual decode performance diagnostic; set MONDRIAN_PREVIEW_DECODE_FIXTURE"]
fn preview_decode_fixture_perf_smoke() {
    let _session_guard = ThreadLocalPreviewDecodeSessionGuard::new();
    let Some(path) = std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").map(PathBuf::from) else {
        eprintln!(
            "MONDRIAN_PREVIEW_DECODE_PERF_JSON={{\"skipped\":\"MONDRIAN_PREVIEW_DECODE_FIXTURE not set\"}}"
        );
        return;
    };
    let timestamp_secs = std::env::var("MONDRIAN_PREVIEW_DECODE_TIMESTAMP")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0);
    let max_width = std::env::var("MONDRIAN_PREVIEW_DECODE_MAX_WIDTH")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let max_height = std::env::var("MONDRIAN_PREVIEW_DECODE_MAX_HEIGHT")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());

    let started = Instant::now();
    let request = covering_decode_request(
        path.as_path(),
        TimelineTime::from_f64_quantized(timestamp_secs, 1_000_000)
            .expect("quantized diagnostic source time"),
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_max_size(max_width, max_height);
    let (decoded_width, decoded_height, rgba_bytes, diagnostics) =
        match decode_preview_frame_cancellable(request, || false).expect("decode preview fixture") {
            PreviewDecodeOutcome::Frame(frame) => (
                frame.width,
                frame.height,
                frame.data.len(),
                frame.diagnostics,
            ),
            PreviewDecodeOutcome::FloatFrame(frame) => (
                frame.width,
                frame.height,
                std::mem::size_of_val(frame.rgba()),
                frame.diagnostics,
            ),
            PreviewDecodeOutcome::Unorm16Frame(frame) => (
                frame.width,
                frame.height,
                std::mem::size_of_val(frame.rgba()),
                frame.diagnostics,
            ),
            other => {
                panic!("still-frame diagnostic requires an owning CPU RGBA payload: {other:?}")
            }
        };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let report = PreviewDecodePerfReport {
        path: path.display().to_string(),
        timestamp_secs,
        max_width,
        max_height,
        decoded_width,
        decoded_height,
        rgba_bytes,
        elapsed_ms,
        diagnostics_elapsed_us: diagnostics.elapsed_us,
        path_kind: diagnostics.path.as_str(),
        cache_hit: diagnostics.cache_hit,
        cpu_resident: diagnostics.cpu_resident,
        seek_performed: diagnostics.seek_performed,
        decoded_frame_count: diagnostics.decoded_frame_count,
        threading_kind: diagnostics.threading_kind.as_str(),
        threading_count: diagnostics.threading_count,
        stage_durations: diagnostics.stage_durations,
    };
    let json = serde_json::to_string(&report).expect("serialize decode perf report");
    eprintln!("MONDRIAN_PREVIEW_DECODE_PERF_JSON={json}");
    clear_thread_local_preview_decode_session();
}

#[test]
fn exact_seek_requires_a_nearer_key_packet_with_a_covering_presentation_prefix() {
    use super::decode_session::nearer_exact_seek_anchor;
    let known = 100;
    let target = 400;
    for (pts, dts, key, expected) in [
        (Some(300), Some(250), true, Some(250)),
        (Some(300), None, true, Some(300)),
        (Some(400), Some(400), true, Some(400)),
        (Some(300), Some(250), false, None),
        (None, Some(250), true, None),
        (Some(401), Some(250), true, None),
        (Some(300), Some(401), true, None),
        (Some(300), Some(100), true, None),
    ] {
        assert_eq!(
            nearer_exact_seek_anchor(&test_packet(pts, dts, key), known, target),
            expected
        );
    }
}

fn ffv1_fixture_context() -> PreviewDecodeSessionContext {
    match std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH") {
        Some(worker) => {
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(PathBuf::from(worker))
                .0
                .build()
        }
        None => PreviewDecodeSessionContext::new(),
    }
}

#[test]
#[ignore = "requires the 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_playback_revisits_subframes_after_prefetch_and_rescale() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let decode = |context: &mut PreviewDecodeSessionContext, time: TimelineTime, limit| {
        let request = covering_decode_request(
            &path,
            time,
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(limit, limit)
        .with_fingerprint(fingerprint)
        .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
        let PreviewDecodeOutcome::FloatFrame(frame) =
            context.decode_cancellable(request, || false).expect("playback decode")
        else {
            panic!("expected CPU working pixels");
        };
        frame
    };
    // The 24 fps frame grid and the container's millisecond grid disagree at
    // frame four. Check both sides of the actual 167 ms successor boundary.
    for target in [
        TimelineTime::new(17, 96).unwrap(),
        TimelineTime::new(4, 24).unwrap(),
    ] {
        let expected = decode(&mut PreviewDecodeSessionContext::new(), target, None);
        let mut context = ffv1_fixture_context();
        let limit = expected.width.max(expected.height) / 2;
        for index in 3..=10 {
            let small = decode(
                &mut context,
                TimelineTime::new(index, 24).unwrap(),
                Some(limit),
            );
            assert!(small.width < expected.width && small.height < expected.height);
        }
        let actual = decode(&mut context, target, None);
        assert_eq!(
            (actual.width, actual.height),
            (expected.width, expected.height)
        );
        assert_eq!(actual.rgba(), expected.rgba());
        assert_eq!(
            actual.diagnostics.temporal_selection(),
            expected.diagnostics.temporal_selection()
        );
        let d = actual.diagnostics;
        assert!(
            !d.seek_performed && d.decoded_frame_count == 0,
            "retained playback interval required another seek or decode: {d:?}"
        );
    }

    // At 125 ms the first request needs no lookahead. A quarter frame
    // later the decoder must observe the successor, but the selected pixels
    // and their downstream working-color identity should survive that work.
    let mut context = ffv1_fixture_context();
    let start = decode(&mut context, TimelineTime::new(3, 24).unwrap(), None);
    let tap = TimelineTime::new(13, 96).unwrap();
    let confirmed = decode(&mut context, tap, None);
    let expected = decode(&mut PreviewDecodeSessionContext::new(), tap, None);
    assert_eq!(confirmed.rgba(), expected.rgba());
    let d = confirmed.diagnostics;
    assert_eq!(
        d.temporal_selection(),
        expected.diagnostics.temporal_selection()
    );
    assert!(!d.cache_hit && d.decoded_frame_count > 0, "{d:?}");
    assert!(std::ptr::eq(start.rgba(), confirmed.rgba()));
    assert_eq!(d.stage_durations.swscale_us, 0);
    assert_eq!(d.stage_durations.rgba_copy_us, 0);
    let edge = decode(&mut context, TimelineTime::new(4, 24).unwrap(), None);
    assert!(std::ptr::eq(start.rgba(), edge.rgba()));
    let next = TimelineTime::new(17, 96).unwrap();
    let after = decode(&mut context, next, None);
    let expected = decode(&mut PreviewDecodeSessionContext::new(), next, None);
    assert!(!std::ptr::eq(start.rgba(), after.rgba()));
    assert_eq!(after.rgba(), expected.rgba());
    assert_eq!(
        after.diagnostics.temporal_selection(),
        expected.diagnostics.temporal_selection()
    );

    // Same-size revisits hit the scaled ring before the decoded surface window.
    // Both shutter taps fall inside the predecessor of the next decoded frame.
    let mut context = ffv1_fixture_context();
    for index in 17..=18 {
        decode(&mut context, TimelineTime::new(index, 24).unwrap(), None);
    }
    let first = TimelineTime::new(70, 96).unwrap();
    let second = TimelineTime::new(71, 96).unwrap();
    let actual = decode(&mut context, first, None);
    let expected = decode(&mut PreviewDecodeSessionContext::new(), second, None);
    assert_eq!(
        actual.diagnostics.path,
        PreviewDecodePath::PlaybackSessionRingHit
    );
    assert_eq!(actual.rgba(), expected.rgba());
    let selection = actual.diagnostics.temporal_selection().unwrap();
    assert_eq!(
        selection.covering_target(mondrian_core::SourceSampleTarget::covering(second)),
        Some(expected.diagnostics.temporal_selection().unwrap()),
        "ring lost the observed successor: {selection:?}"
    );
}

fn decode_ffv1_still(
    path: &std::path::Path,
    fingerprint: &MediaFileFingerprint,
    context: &mut PreviewDecodeSessionContext,
    time: TimelineTime,
) -> super::FloatRgbaFrame {
    let request = covering_decode_request(
        path,
        time,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_fingerprint(*fingerprint)
    .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
    let PreviewDecodeOutcome::FloatFrame(frame) =
        context.decode_cancellable(request, || false).expect("exact CPU still")
    else {
        panic!("expected CPU working pixels");
    };
    frame
}

#[test]
#[ignore = "requires the 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_still_lookback_preserves_forward_continuity() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let mut context = ffv1_fixture_context();
    // Decode the current picture, two historical shutter taps, then the
    // future tap which still falls inside the original picture's interval.
    for tick in [10, 8, 9, 11] {
        let time = TimelineTime::new(tick, 48).unwrap();
        let expected = decode_ffv1_still(
            &path,
            &fingerprint,
            &mut PreviewDecodeSessionContext::new(),
            time,
        );
        let actual = decode_ffv1_still(&path, &fingerprint, &mut context, time);
        assert_eq!(
            actual.diagnostics.temporal_selection(),
            expected.diagnostics.temporal_selection(),
            "still selection at {tick}/48 after historical requests"
        );
        assert_eq!(actual.rgba(), expected.rgba());
    }
}

#[test]
#[ignore = "requires a 72-frame, 24 fps FFV1 Matroska fixture with key packets at frames 0 and 60"]
fn native_ffv1_still_reuses_a_proven_predecessor_at_the_gop_tail() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let decode = |context: &mut PreviewDecodeSessionContext, time: TimelineTime| {
        decode_ffv1_still(&path, &fingerprint, context, time)
    };
    let terminal = TimelineTime::new(71, 24).unwrap();
    let preceding = TimelineTime::new(2 * 71 - 1, 2 * 24).unwrap();
    let expected = decode(&mut PreviewDecodeSessionContext::new(), preceding);
    let mut context = ffv1_fixture_context();
    let last = decode(&mut context, terminal);
    assert_ne!(
        last.diagnostics.selected_pts,
        expected.diagnostics.selected_pts
    );

    let retained = decode(&mut context, preceding);
    assert_eq!(retained.rgba(), expected.rgba());
    assert_eq!(
        retained.diagnostics.temporal_selection(),
        expected.diagnostics.temporal_selection()
    );
    assert!(
        !retained.diagnostics.seek_performed && retained.diagnostics.decoded_frame_count == 0,
        "the settled predecessor must reuse pixels without another seek or decode: {:?}",
        retained.diagnostics
    );

    // A lower-resolution current picture must not invalidate the unscaled
    // shutter tap, nor can its scaled pixels satisfy the full-size request.
    let mut context = ffv1_fixture_context();
    let limit = Some(expected.width.max(expected.height) / 2);
    let small = covering_decode_request(
        &path,
        terminal,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        test_source_color(),
    )
    .with_max_size(limit, limit)
    .with_fingerprint(fingerprint)
    .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
    let PreviewDecodeOutcome::FloatFrame(small) =
        context.decode_cancellable(small, || false).unwrap()
    else {
        panic!("expected a scaled still");
    };
    assert!(small.width < expected.width && small.height < expected.height);
    let full = decode(&mut context, preceding);
    assert_eq!((full.width, full.height), (expected.width, expected.height));
    assert_eq!(full.rgba(), expected.rgba());
    assert_eq!(
        full.diagnostics.temporal_selection(),
        expected.diagnostics.temporal_selection()
    );
    assert!(
        !full.diagnostics.seek_performed && full.diagnostics.decoded_frame_count == 0,
        "rescale repeated the GOP decode: {:?}",
        full.diagnostics
    );
}

#[test]
#[ignore = "requires a 72-frame, 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_playback_hands_drained_software_pictures_to_a_fresh_still() {
    use super::PreviewSourceFieldProcessing::{Automatic, Progressive};
    use crate::PreviewDecodeSessionFamily;

    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let at = |quarter| TimelineTime::new(quarter, 96).unwrap();
    let end = 71 * 4;
    let reference = |time| {
        decode_ffv1_still(
            &path,
            &fingerprint,
            &mut PreviewDecodeSessionContext::new(),
            time,
        )
    };
    let last = reference(at(end + 1));
    let limit = Some(last.width.max(last.height) / 2);
    let handoff = |time, fields| {
        let mut playback = ffv1_fixture_context();
        let request = covering_decode_request(
            &path,
            time,
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(limit, limit)
        .with_fingerprint(fingerprint)
        .with_field_processing(fields);
        let PreviewDecodeOutcome::FloatFrame(small) =
            playback.decode_cancellable(request, || false).unwrap()
        else {
            panic!("expected reduced software pixels");
        };
        assert!(small.width < last.width && small.height < last.height);
        let resources = playback.worker_resources().clone();
        playback.clear_family(PreviewDecodeSessionFamily::Playback);
        assert_eq!(playback.resident_session_count(), 0);
        drop(playback);
        PreviewDecodeSessionContext::with_worker_resources(resources)
    };
    for first in [end, end - 2] {
        let mut still = handoff(at(end + 1), Progressive);
        for quarter in [first, end - 2, end - 1, end + 1] {
            let time = at(quarter);
            let actual = decode_ffv1_still(&path, &fingerprint, &mut still, time);
            let expected = reference(time);
            assert_eq!(
                actual.diagnostics.temporal_selection(),
                expected.diagnostics.temporal_selection()
            );
            assert_eq!(actual.rgba(), expected.rgba());
            assert!(!actual.diagnostics.seek_performed);
            assert_eq!(
                actual.diagnostics.decoded_frame_count, 0,
                "quarter {quarter}"
            );
        }
        // A historical miss must go through normal decoding, and returning
        // to the final interval must still agree with a cold cursor.
        let earlier = decode_ffv1_still(&path, &fingerprint, &mut still, at(end - 12));
        assert!(earlier.diagnostics.decoded_frame_count > 0);
        assert_eq!(earlier.rgba(), reference(at(end - 12)).rgba());
        let revisit = decode_ffv1_still(&path, &fingerprint, &mut still, at(end + 1));
        assert_eq!(revisit.rgba(), last.rgba());
    }

    let mut cleared = handoff(at(end + 1), Progressive);
    cleared.clear();
    let mut resumed = handoff(at(end + 1), Progressive);
    resumed.clear_family(PreviewDecodeSessionFamily::Interactive);
    for mut cold in [
        cleared,
        resumed,
        handoff(at(end + 1), Automatic),
        handoff(at(8), Progressive),
    ] {
        let actual = decode_ffv1_still(&path, &fingerprint, &mut cold, at(end + 1));
        assert!(actual.diagnostics.decoded_frame_count > 0);
        assert_eq!(actual.rgba(), last.rgba());
    }
}

#[test]
#[ignore = "requires 72 frames of 720p24 FFV1 Matroska at 1 ms and MONDRIAN_PREVIEW_DECODE_THREADS=10"]
fn native_threaded_drain_preserves_the_predecessor_of_a_prefetched_picture() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    // The second order revisits earlier outputs. It makes the exact
    // picture selected at 2458 ms the least recently used one at drain.
    for revisit in [false, true] {
        let mut context = ffv1_fixture_context();
        let mut read = |ms| {
            let request = covering_decode_request(
                &path,
                TimelineTime::new(ms, 1000).unwrap(),
                PreviewDecodeAccessMode::PlaybackCursor,
                test_source_color(),
            )
            .with_fingerprint(fingerprint)
            .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
            let PreviewDecodeOutcome::FloatFrame(frame) =
                context.decode_cancellable(request, || false).unwrap()
            else {
                panic!("expected CPU working pixels");
            };
            frame
        };
        // A whole-frame request can fall one millisecond before the next
        // Matroska timestamp. Its output does not cover the later subframe.
        for ms in [2208, 2250, 2291, 2333, 2375, 2416, 2458] {
            read(ms);
        }
        if revisit {
            read(2312);
        }
        read(2500);
        if revisit {
            read(2343);
        }
        let prior = read(2541);
        assert_eq!(
            prior.diagnostics.temporal_selection().unwrap().selected_pts,
            2500
        );
        read(2583);
        if revisit {
            read(2437);
        }
        let drain = read(2625);
        assert_eq!(drain.diagnostics.threading_count, 10);
        assert_eq!(drain.diagnostics.decoded_frame_count, 9);
        let subframe = if revisit { (2468, 2458) } else { (2552, 2542) };
        for (ms, pts) in [subframe, (2708, 2708), (2927, 2917)] {
            let frame = read(ms);
            let expected = decode_ffv1_still(
                &path,
                &fingerprint,
                &mut PreviewDecodeSessionContext::new(),
                TimelineTime::new(ms, 1000).unwrap(),
            );
            assert_eq!(
                frame.diagnostics.temporal_selection().unwrap().selected_pts,
                pts
            );
            assert_eq!(frame.rgba(), expected.rgba());
            assert!(!frame.diagnostics.seek_performed);
            assert_eq!(frame.diagnostics.decoded_frame_count, 0);
        }
    }
}

#[test]
#[ignore = "requires the 72-frame, 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_retained_exact_start_keeps_the_drained_tail_after_rescaling() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let mut context = ffv1_fixture_context();
    let mut decode = |quarter, limit| {
        let request = covering_decode_request(
            &path,
            TimelineTime::new(quarter, 96).unwrap(),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_max_size(limit, limit)
        .with_fingerprint(fingerprint)
        .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
        let PreviewDecodeOutcome::FloatFrame(frame) =
            context.decode_cancellable(request, || false).unwrap()
        else {
            panic!("expected CPU working pixels");
        };
        frame
    };
    let end = 71 * 4;
    // First drain inside the final presentation interval. A larger output
    // must reselect the retained decoded picture, not reuse the small raster.
    let small = decode(end + 1, Some(640));
    let terminal = small.diagnostics.temporal_selection().unwrap();
    assert_eq!(
        terminal.extent_source,
        super::PreviewTemporalExtentSource::TerminalDuration
    );
    let exact = decode(end, None);
    assert!(exact.width > small.width);
    assert_eq!(exact.diagnostics.decoded_frame_count, 0);
    let selected = exact.diagnostics.temporal_selection().unwrap();
    let instant = TimelineTime::new(end + 1, 96).unwrap();
    let cold = decode_ffv1_still(
        &path,
        &fingerprint,
        &mut PreviewDecodeSessionContext::new(),
        instant,
    );
    assert_eq!(exact.rgba(), cold.rgba());
    assert_eq!(selected.extent_source, terminal.extent_source);
    assert_eq!(
        selected.covering_target(SourceSampleTarget::covering(instant)),
        Some(terminal)
    );
    let outside =
        TimelineTime::new(selected.selected_pts + selected.selected_duration_pts, 1000).unwrap();
    assert!(selected.covering_target(SourceSampleTarget::covering(outside)).is_none());
}

#[test]
#[ignore = "requires the 72-frame, 24 fps FFV1 Matroska fixture with millisecond timestamps"]
fn native_ffv1_drained_tail_reuses_subframes_only_inside_the_final_extent() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let fingerprint = MediaFileFingerprint::capture(&path);
    let mut context = ffv1_fixture_context();
    let decode = |context: &mut PreviewDecodeSessionContext, time| {
        let request = covering_decode_request(
            &path,
            time,
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color(),
        )
        .with_fingerprint(fingerprint)
        .with_field_processing(super::PreviewSourceFieldProcessing::Progressive);
        let PreviewDecodeOutcome::FloatFrame(frame) =
            context.decode_cancellable(request, || false).unwrap()
        else {
            panic!("expected CPU working pixels");
        };
        frame
    };
    // Both taps fall strictly inside the final picture, requiring drain
    // even when the decoder emits the final packet without frame delay.
    let first = decode(&mut context, TimelineTime::new(71 * 4 + 1, 96).unwrap());
    let tail = first.diagnostics.temporal_selection().unwrap();
    assert_eq!(
        tail.extent_source,
        super::PreviewTemporalExtentSource::TerminalDuration
    );
    let next = TimelineTime::new(71 * 4 + 2, 96).unwrap();
    let projected = tail.covering_target(SourceSampleTarget::covering(next)).unwrap();
    let cold = decode_ffv1_still(
        &path,
        &fingerprint,
        &mut PreviewDecodeSessionContext::new(),
        next,
    );
    let hit = decode(&mut context, next);
    assert_eq!(
        hit.diagnostics.path,
        PreviewDecodePath::PlaybackSessionRingHit
    );
    assert_eq!(hit.diagnostics.decoded_frame_count, 0);
    assert_eq!(hit.rgba(), cold.rgba());
    assert_eq!(hit.diagnostics.temporal_selection(), Some(projected));
    assert_eq!(cold.diagnostics.temporal_selection(), Some(projected));
    let end = TimelineTime::new(tail.selected_pts + tail.selected_duration_pts, 1000).unwrap();
    assert!(tail.covering_target(SourceSampleTarget::covering(end)).is_none());
}

#[test]
#[ignore = "requires a 72-frame, 24 fps FFV1 Matroska fixture with key packets at frames 0 and 60"]
fn native_cold_ffv1_tail_seek_uses_the_nearer_verified_key_packet() {
    let _session_guard = ThreadLocalPreviewDecodeSessionGuard::new();
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
    );
    let request = |index, field_processing| {
        covering_decode_request(
            &path,
            TimelineTime::new(index, 24).expect("exact fixture sample"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        )
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_field_processing(field_processing)
    };
    let decode = |index, field_processing| {
        let outcome = decode_preview_frame_cancellable(request(index, field_processing), || false)
            .expect("exact still decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("expected a CPU working frame");
        };
        frame
    };
    // Warm the known GOP root for an independent exact selection, then start
    // the final request with no retained decoder or packet cursor.
    clear_thread_local_preview_decode_session();
    let progressive = super::PreviewSourceFieldProcessing::Progressive;
    let _ = decode(60, progressive);
    let near_reference = decode(63, progressive);
    let reference = decode(71, progressive);
    clear_thread_local_preview_decode_session();
    let _ = decode(2, progressive);
    // The distance from the known origin is below the full-decode window.
    let shorter = decode(63, progressive);
    assert_eq!(shorter.diagnostics.seek_index_anchor_pts, Some(2500));
    assert!(shorter.diagnostics.decoded_frame_count <= 5);
    assert_eq!(shorter.rgba(), near_reference.rgba());
    assert_eq!(
        shorter.diagnostics.temporal_selection(),
        near_reference.diagnostics.temporal_selection()
    );
    clear_thread_local_preview_decode_session();
    let _ = decode(2, progressive);
    let live = decode(71, progressive);
    clear_thread_local_preview_decode_session();
    let cold = decode(71, progressive);
    for (mode, tail) in [("live", live), ("cold", cold)] {
        assert_eq!(
            tail.diagnostics.temporal_selection(),
            reference.diagnostics.temporal_selection()
        );
        assert_eq!(tail.rgba(), reference.rgba());
        assert_eq!(
            tail.diagnostics.seek_index_anchor_pts,
            Some(2500),
            "{mode} seek root"
        );
        assert!(tail.diagnostics.decoded_frame_count <= 13, "{mode} preroll");
        println!(
            "FFV1 {mode} exact tail seek decoded {} pictures",
            tail.diagnostics.decoded_frame_count
        );
    }

    clear_thread_local_preview_decode_session();
    let automatic = decode(71, super::PreviewSourceFieldProcessing::Automatic);
    assert_eq!(automatic.diagnostics.seek_index_anchor_pts, Some(0));
    let interval = |selection: super::PreviewDecodeTemporalSelection| {
        let clock = selection.selection_clock.expect("fixture selection clock");
        let at = |pts| {
            TimelineTime::new((pts - clock.start_pts) * clock.numerator, clock.denominator)
                .expect("exact fixture source time")
        };
        [
            at(selection.selected_pts),
            at(selection.selected_pts + selection.selected_duration_pts),
        ]
    };
    assert_eq!(
        interval(automatic.diagnostics.temporal_selection().unwrap()),
        interval(reference.diagnostics.temporal_selection().unwrap()),
    );
    assert_eq!(automatic.rgba(), reference.rgba());

    if let Some(worker) = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH") {
        let (bootstrap, observer) =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(PathBuf::from(
                worker,
            ));
        let mut context = bootstrap.build();
        let early = context.decode_cancellable(request(2, progressive), || false).unwrap();
        assert!(matches!(early, PreviewDecodeOutcome::FloatFrame(_)));
        drop(early);
        let tail = context.decode_cancellable(request(71, progressive), || false).unwrap();
        let PreviewDecodeOutcome::FloatFrame(tail) = tail else {
            panic!("expected exact CPU output from the live packet worker");
        };
        assert_eq!(
            tail.diagnostics.temporal_selection(),
            reference.diagnostics.temporal_selection()
        );
        assert_eq!(tail.rgba(), reference.rgba());
        assert_eq!(tail.diagnostics.seek_index_anchor_pts, Some(2500));
        assert!(tail.diagnostics.decoded_frame_count <= 13);
        drop(tail);
        context.clear_family(crate::PreviewDecodeSessionFamily::Interactive);
        assert_eq!(context.resident_session_count(), 0);
        let tail = context.decode_cancellable(request(71, progressive), || false).unwrap();
        let PreviewDecodeOutcome::FloatFrame(tail) = tail else {
            panic!("expected exact CPU output through the packet worker");
        };
        assert_eq!(tail.diagnostics.seek_index_anchor_pts, Some(2500));
        assert_eq!(
            tail.diagnostics.temporal_selection(),
            reference.diagnostics.temporal_selection()
        );
        assert_eq!(tail.rgba(), reference.rgba());
        drop(tail);
        context.clear();
        let evidence = observer.snapshot().isolated_demux;
        assert_eq!(evidence.session_launches, 1);
        assert_eq!(evidence.ready_sessions, 1);
        assert_eq!(evidence.active_sessions, 0);
        assert_eq!(evidence.reaped_sessions(), evidence.session_launches);
    }
}

#[test]
#[ignore = "requires a three-second 25 fps HEVC Main10 fixture with reordered open GOPs; set MONDRIAN_PREVIEW_DECODE_FIXTURE"]
fn native_reordered_gop_seeks_preserve_exact_covering_intervals() {
    let _session_guard = ThreadLocalPreviewDecodeSessionGuard::new();
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE")
            .expect("explicit synthetic HEVC fixture is required"),
    );
    clear_thread_local_preview_decode_session();
    // Both sides of the 24-frame GOP boundaries, sampled by a 24 fps program.
    // Descending requests also prove that the reused owner really seeks back.
    for frame_index in (0..70).chain((0..70).rev()) {
        let request = covering_decode_request(
            &path,
            TimelineTime::new(frame_index, 24).expect("exact program sample"),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            test_source_color(),
        );
        let outcome = decode_preview_frame_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("program frame {frame_index}: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("Main10 software decode must retain unclamped source-encoded Float32 precision");
        };
        assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 10);
        assert_eq!(
            frame.rgba().len(),
            frame.width as usize * frame.height as usize * 4
        );
        let selection = frame.diagnostics.temporal_selection().expect("proven temporal extent");
        let requested = frame.diagnostics.requested_pts.expect("requested stream coordinate");
        assert!(
            selection.selected_pts <= requested,
            "program frame {frame_index}"
        );
        assert!(
            requested < selection.selected_pts + selection.selected_duration_pts,
            "program frame {frame_index}"
        );
    }
    clear_thread_local_preview_decode_session();
}

#[test]
#[ignore = "requires a tagged 25i interlaced fixture and packaged demux worker"]
fn interlaced_field_rate_decode_preserves_half_picture_coverage() {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_INTERLACED_DECODE_FIXTURE")
            .expect("explicit interlaced fixture is required"),
    );
    let demux_worker = PathBuf::from(
        std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH")
            .expect("explicit packaged demux worker is required"),
    );
    let input = ffmpeg::format::input(&path).expect("open interlaced fixture metadata");
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .expect("interlaced fixture video stream");
    let stream_time_base = stream.time_base();
    let stream_start_pts = match stream.start_time() {
        value if value == ffmpeg::ffi::AV_NOPTS_VALUE => 0,
        value => value,
    };
    let fingerprint = MediaFileFingerprint::capture(&path);
    for field_processing in [
        super::PreviewSourceFieldProcessing::MotionAdaptiveFieldRate {
            dominance: mondrian_core::PictureFieldDominance::TopFirst,
        },
        super::PreviewSourceFieldProcessing::Automatic,
    ] {
        let (bootstrap, observer) =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(demux_worker.clone());
        let mut decoder = bootstrap.build();
        let mut initial_seek = covering_decode_request(
            &path,
            TimelineTime::new(2, 50).expect("exact initial seek time"),
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color().with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709),
        )
        .with_fingerprint(fingerprint)
        .with_field_processing(field_processing);
        initial_seek.representation = PreviewDecodeRepresentation::CompactCpuYuv;
        let initial = decoder
            .decode_cancellable(initial_seek, || false)
            .expect("fresh session must resolve a nonzero target through real packet evidence");
        let PreviewDecodeOutcome::CpuYuvFrame(initial) = initial else {
            panic!("initial interlaced seek must retain compact YUV");
        };
        let expected_initial_pts = super::source_sample_to_selection_pts(
            SourceSampleTarget::covering(TimelineTime::new(2, 50).expect("initial time")),
            stream_time_base,
            stream_start_pts,
            2,
        )
        .expect("initial field selection target");
        assert_eq!(
            initial
                .diagnostics
                .temporal_selection()
                .expect("initial temporal proof")
                .selected_pts,
            expected_initial_pts
        );
        decoder.clear();
        // Return across GOP boundaries after observing the initial decode root.
        // MPEG-PS locator indexes may label dependent packets as keyframes;
        // an exact random access must verify the packet, not trust that label.
        for (request_index, field_index) in (0..16).chain([40, 2, 31, 0, 15]).enumerate() {
            let source_time = TimelineTime::new(field_index, 50).expect("exact 25i field time");
            let next_source_time =
                TimelineTime::new(field_index + 1, 50).expect("exact next 25i field time");
            let expected_pts = super::source_sample_to_selection_pts(
                SourceSampleTarget::covering(source_time),
                stream_time_base,
                stream_start_pts,
                2,
            )
            .expect("exact field-rate selection target");
            let expected_next_pts = super::source_sample_to_selection_pts(
                SourceSampleTarget::covering(next_source_time),
                stream_time_base,
                stream_start_pts,
                2,
            )
            .expect("exact next field-rate selection target");
            let mut request = covering_decode_request(
                &path,
                source_time,
                PreviewDecodeAccessMode::PlaybackCursor,
                test_source_color().with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709),
            )
            .with_fingerprint(fingerprint)
            .with_field_processing(field_processing);
            request.representation = PreviewDecodeRepresentation::CompactCpuYuv;
            let outcome = decoder.decode_cancellable(request, || false).unwrap_or_else(|error| {
                panic!("{field_processing:?} field {field_index}: {error}")
            });
            let PreviewDecodeOutcome::CpuYuvFrame(frame) = outcome else {
                panic!("interlaced software decode must retain compact YUV");
            };
            if request_index == 0 {
                assert!(
                    !frame.diagnostics.seek_performed,
                    "preserve the pristine packet prefix"
                );
            } else if request_index == 17 {
                assert!(
                    frame.diagnostics.seek_performed,
                    "the backward request must exercise seek"
                );
            }
            let selection = frame.diagnostics.temporal_selection().expect("proven temporal extent");
            assert_eq!(selection.requested_pts, expected_pts);
            assert_eq!(selection.selected_pts, expected_pts);
            assert_eq!(
                selection.selected_duration_pts,
                expected_next_pts - expected_pts
            );
            assert!(!selection.temporal_approximation);
        }

        decoder.clear();
        // Rebinding the output must not discard delayed fields. Compare
        // each full-size result with uninterrupted field-rate playback.
        let mut reference =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(demux_worker.clone())
                .0
                .build();
        for index in 0..16 {
            let decode = |context: &mut PreviewDecodeSessionContext, limit| {
                let request = covering_decode_request(
                    &path,
                    TimelineTime::new(index, 50).unwrap(),
                    PreviewDecodeAccessMode::PlaybackCursor,
                    test_source_color().with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709),
                )
                .with_max_size(limit, limit)
                .with_fingerprint(fingerprint)
                .with_field_processing(field_processing);
                let PreviewDecodeOutcome::FloatFrame(frame) =
                    context.decode_cancellable(request, || false).unwrap()
                else {
                    panic!("expected working pixels for field {index}");
                };
                frame
            };
            let expected = decode(&mut reference, None);
            let reduced = index % 4 < 2;
            let limit = reduced.then_some(expected.width.max(expected.height) / 2);
            let actual = decode(&mut decoder, limit);
            assert_eq!(
                actual.diagnostics.temporal_selection(),
                expected.diagnostics.temporal_selection(),
                "{field_processing:?} field {index}"
            );
            if reduced {
                assert!(actual.width < expected.width && actual.height < expected.height);
            } else {
                assert_eq!(
                    (actual.width, actual.height),
                    (expected.width, expected.height)
                );
                assert!(
                    actual.rgba() == expected.rgba(),
                    "field {index} changed after rescaling"
                );
            }
        }
        decoder.clear();
        let demux = observer.snapshot().isolated_demux;
        assert!(
            demux.completed_reads > 0 && demux.clean_closes > 0 && demux.active_sessions == 0,
            "{field_processing:?} did not close the isolated demux owner: {demux:?}"
        );
    }
}

#[test]
#[ignore = "manual sequential decode performance diagnostic; set MONDRIAN_PREVIEW_DECODE_FIXTURE"]
fn preview_decode_fixture_sequence_perf_smoke() {
    let Some(path) = std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").map(PathBuf::from) else {
        eprintln!(
            "MONDRIAN_PREVIEW_DECODE_SEQUENCE_PERF_JSON={{\"skipped\":\"MONDRIAN_PREVIEW_DECODE_FIXTURE not set\"}}"
        );
        return;
    };
    let start_secs = std::env::var("MONDRIAN_PREVIEW_DECODE_TIMESTAMP")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let frame_rate_spec =
        std::env::var("MONDRIAN_PREVIEW_DECODE_FRAME_RATE").unwrap_or_else(|_| "25/1".to_owned());
    let exact_frame_rate = frame_rate_spec.split_once('/').and_then(|(numerator, denominator)| {
        let numerator = numerator.parse::<i64>().ok()?;
        let denominator = denominator.parse::<i64>().ok()?;
        (numerator > 0 && denominator > 0).then_some((numerator, denominator))
    });
    let frame_rate = exact_frame_rate
        .map(|(numerator, denominator)| numerator as f64 / denominator as f64)
        .or_else(|| frame_rate_spec.parse::<f64>().ok())
        .unwrap_or(25.0)
        .max(1.0);
    let frame_count = std::env::var("MONDRIAN_PREVIEW_DECODE_SEQUENCE_FRAMES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(25)
        .clamp(1, 240);
    let max_width = std::env::var("MONDRIAN_PREVIEW_DECODE_MAX_WIDTH")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let max_height = std::env::var("MONDRIAN_PREVIEW_DECODE_MAX_HEIGHT")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let p95_budget_us = std::env::var("MONDRIAN_PREVIEW_DECODE_P95_BUDGET_US")
        .ok()
        .and_then(|value| value.parse::<u64>().ok());
    let compact_yuv = std::env::var("MONDRIAN_PREVIEW_DECODE_COMPACT_YUV")
        .ok()
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
    let demux_worker = std::env::var_os("MONDRIAN_PREVIEW_DEMUX_WORKER_PATH").map(PathBuf::from);

    clear_thread_local_preview_decode_session();
    let (mut context, demux_mode, demux_observer) = if let Some(worker) = demux_worker {
        let (bootstrap, observer) =
            PreviewDecodeSessionContext::observed_bootstrap_with_demux_worker(worker);
        (bootstrap.build(), "isolated_process", Some(observer))
    } else {
        (PreviewDecodeSessionContext::new(), "in_process", None)
    };
    let representation = if compact_yuv {
        PreviewDecodeRepresentation::CompactCpuYuv
    } else {
        PreviewDecodeRepresentation::NativeCpu
    };
    let representation_name = if compact_yuv {
        "compact_cpu_yuv"
    } else {
        "native_cpu"
    };
    let access_mode = PreviewDecodeAccessMode::PlaybackCursor;
    let fingerprint = MediaFileFingerprint::capture(&path);
    let mut frames = Vec::with_capacity(frame_count);
    let mut total_us = 0u64;
    let mut max_us = 0u64;
    let mut uncached_total_us = 0u64;
    let mut uncached_frame_count = 0usize;
    let mut uncached_max_us = 0u64;
    let mut total_stage_durations = PreviewDecodeStageDurations::default();
    let mut max_frame_stage_durations = PreviewDecodeStageDurations::default();
    let start_time = TimelineTime::from_f64_quantized(start_secs, 1_000_000)
        .expect("quantized diagnostic start time");
    let started = Instant::now();
    for index in 0..frame_count {
        let source_time = if let Some((numerator, denominator)) = exact_frame_rate {
            let frame_numerator = i64::try_from(index)
                .expect("bounded diagnostic frame index")
                .checked_mul(denominator)
                .expect("bounded diagnostic frame offset");
            start_time
                .checked_add(
                    TimelineTime::new(frame_numerator, numerator)
                        .expect("exact diagnostic frame offset"),
                )
                .expect("bounded diagnostic source time")
        } else {
            TimelineTime::from_f64_quantized(start_secs + index as f64 / frame_rate, 1_000_000)
                .expect("quantized diagnostic source time")
        };
        let timestamp_secs = source_time.to_f64();
        let frame_started = Instant::now();
        let mut request = covering_decode_request(
            path.as_path(),
            source_time,
            PreviewDecodeAccessMode::PlaybackCursor,
            test_source_color().with_yuv_matrix_fallback(DecodedVideoMatrix::Bt709),
        )
        .with_max_size(max_width, max_height)
        .with_fingerprint(fingerprint);
        request.representation = representation;
        let (decoded_width, decoded_height, diagnostics) = match context
            .decode_cancellable(request, || false)
            .expect("decode preview fixture frame")
        {
            PreviewDecodeOutcome::Frame(frame) => (frame.width, frame.height, frame.diagnostics),
            PreviewDecodeOutcome::FloatFrame(frame) => {
                (frame.width, frame.height, frame.diagnostics)
            }
            PreviewDecodeOutcome::Unorm16Frame(frame) => {
                (frame.width, frame.height, frame.diagnostics)
            }
            PreviewDecodeOutcome::Canceled(_) => {
                panic!("playback sequence perf decode canceled")
            }
            PreviewDecodeOutcome::NativeGpuFrame(_) => {
                panic!("playback sequence perf decode requires CPU RGBA output")
            }
            PreviewDecodeOutcome::CpuYuvFrame(frame) if compact_yuv => {
                (frame.width, frame.height, frame.diagnostics)
            }
            PreviewDecodeOutcome::CpuYuvFrame(_) => {
                panic!("native CPU playback perf decode returned compact GPU input")
            }
        };
        let elapsed_us = duration_us(frame_started.elapsed());
        total_us = total_us.saturating_add(elapsed_us);
        max_us = max_us.max(elapsed_us);
        if !diagnostics.cache_hit {
            uncached_total_us = uncached_total_us.saturating_add(elapsed_us);
            uncached_frame_count = uncached_frame_count.saturating_add(1);
            uncached_max_us = uncached_max_us.max(elapsed_us);
        }
        total_stage_durations.accumulate(diagnostics.stage_durations);
        max_frame_stage_durations =
            max_stage_durations(max_frame_stage_durations, diagnostics.stage_durations);
        frames.push(PreviewDecodeSequenceFrameReport {
            index,
            timestamp_secs,
            elapsed_us,
            decoded_width,
            decoded_height,
            cache_hit: diagnostics.cache_hit,
            seek_performed: diagnostics.seek_performed,
            decoded_frame_count: diagnostics.decoded_frame_count,
            threading_kind: diagnostics.threading_kind.as_str(),
            threading_count: diagnostics.threading_count,
            stage_durations: diagnostics.stage_durations,
        });
    }
    let wall_us = duration_us(started.elapsed());
    let p95_us = percentile_upper_bound_us(frames.iter().map(|frame| frame.elapsed_us), 95);
    let uncached_p95_us = percentile_upper_bound_us(
        frames.iter().filter(|frame| !frame.cache_hit).map(|frame| frame.elapsed_us),
        95,
    );
    context.clear();
    let isolated_demux = demux_observer.map(|observer| observer.snapshot().isolated_demux);
    let report = PreviewDecodeSequencePerfReport {
        path: path.display().to_string(),
        demux_mode,
        representation: representation_name,
        access_mode: access_mode.as_str(),
        start_secs,
        frame_rate,
        frame_rate_numerator: exact_frame_rate.map(|(numerator, _)| numerator),
        frame_rate_denominator: exact_frame_rate.map(|(_, denominator)| denominator),
        frame_count,
        max_width,
        max_height,
        total_us,
        wall_us,
        avg_us: total_us / frame_count as u64,
        p95_us,
        max_us,
        uncached_frame_count,
        uncached_avg_us: average_us(uncached_total_us, uncached_frame_count),
        uncached_p95_us,
        uncached_max_us,
        p95_budget_us,
        total_stage_durations,
        max_frame_stage_durations,
        isolated_demux,
        frames,
    };
    let json = serde_json::to_string(&report).expect("serialize sequence decode perf report");
    eprintln!(
        "MONDRIAN_PREVIEW_DECODE_SEQUENCE_PERF_SUMMARY path=\"{}\" demux_mode={} representation={} access_mode={} frames={} avg_us={} p95_us={} max_us={} uncached_frames={} uncached_avg_us={} uncached_p95_us={} uncached_max_us={} p95_budget_us={:?} packet_decode_us={} hardware_transfer_us={} swscale_us={} rgba_copy_us={}",
        report.path,
        report.demux_mode,
        report.representation,
        report.access_mode,
        report.frame_count,
        report.avg_us,
        report.p95_us,
        report.max_us,
        report.uncached_frame_count,
        report.uncached_avg_us,
        report.uncached_p95_us,
        report.uncached_max_us,
        report.p95_budget_us,
        report.total_stage_durations.packet_decode_us,
        report.total_stage_durations.hardware_transfer_us,
        report.total_stage_durations.swscale_us,
        report.total_stage_durations.rgba_copy_us,
    );
    eprintln!("MONDRIAN_PREVIEW_DECODE_SEQUENCE_PERF_JSON={json}");
    if let Some(p95_budget_us) = report.p95_budget_us {
        assert!(
            report.p95_us <= p95_budget_us,
            "preview decode p95 {}us exceeded budget {}us",
            report.p95_us,
            p95_budget_us
        );
    }
    clear_thread_local_preview_decode_session();
}

fn average_us(total_us: u64, frame_count: usize) -> u64 {
    if frame_count == 0 {
        return 0;
    }
    total_us / frame_count as u64
}

fn max_stage_durations(
    lhs: PreviewDecodeStageDurations,
    rhs: PreviewDecodeStageDurations,
) -> PreviewDecodeStageDurations {
    PreviewDecodeStageDurations {
        session_open_us: lhs.session_open_us.max(rhs.session_open_us),
        output_lease_wait_us: lhs.output_lease_wait_us.max(rhs.output_lease_wait_us),
        cache_lookup_us: lhs.cache_lookup_us.max(rhs.cache_lookup_us),
        seek_us: lhs.seek_us.max(rhs.seek_us),
        packet_decode_us: lhs.packet_decode_us.max(rhs.packet_decode_us),
        hardware_transfer_us: lhs.hardware_transfer_us.max(rhs.hardware_transfer_us),
        swscale_us: lhs.swscale_us.max(rhs.swscale_us),
        rgba_copy_us: lhs.rgba_copy_us.max(rhs.rgba_copy_us),
        external_process_us: lhs.external_process_us.max(rhs.external_process_us),
    }
}

fn percentile_upper_bound_us(samples: impl Iterator<Item = u64>, percentile: usize) -> u64 {
    let mut samples = samples.collect::<Vec<_>>();
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let percentile = percentile.min(100);
    let rank = samples.len().saturating_mul(percentile).saturating_add(99) / 100;
    samples[rank.saturating_sub(1).min(samples.len() - 1)]
}

#[derive(Debug, Serialize)]
struct PreviewDecodePerfReport {
    path: String,
    timestamp_secs: f64,
    max_width: Option<u32>,
    max_height: Option<u32>,
    decoded_width: u32,
    decoded_height: u32,
    rgba_bytes: usize,
    elapsed_ms: u64,
    diagnostics_elapsed_us: u64,
    path_kind: &'static str,
    cache_hit: bool,
    cpu_resident: bool,
    seek_performed: bool,
    decoded_frame_count: u32,
    threading_kind: &'static str,
    threading_count: u32,
    stage_durations: PreviewDecodeStageDurations,
}

#[derive(Debug, Serialize)]
struct PreviewDecodeSequencePerfReport {
    path: String,
    demux_mode: &'static str,
    representation: &'static str,
    access_mode: &'static str,
    start_secs: f64,
    frame_rate: f64,
    frame_rate_numerator: Option<i64>,
    frame_rate_denominator: Option<i64>,
    frame_count: usize,
    max_width: Option<u32>,
    max_height: Option<u32>,
    total_us: u64,
    wall_us: u64,
    avg_us: u64,
    p95_us: u64,
    max_us: u64,
    uncached_frame_count: usize,
    uncached_avg_us: u64,
    uncached_p95_us: u64,
    uncached_max_us: u64,
    p95_budget_us: Option<u64>,
    total_stage_durations: PreviewDecodeStageDurations,
    max_frame_stage_durations: PreviewDecodeStageDurations,
    isolated_demux: Option<PreviewIsolatedDemuxExecutionEvidence>,
    frames: Vec<PreviewDecodeSequenceFrameReport>,
}

#[derive(Debug, Serialize)]
struct PreviewDecodeSequenceFrameReport {
    index: usize,
    timestamp_secs: f64,
    elapsed_us: u64,
    decoded_width: u32,
    decoded_height: u32,
    cache_hit: bool,
    seek_performed: bool,
    decoded_frame_count: u32,
    threading_kind: &'static str,
    threading_count: u32,
    stage_durations: PreviewDecodeStageDurations,
}

fn reduced_test_stream() -> crate::info::VideoStreamInfo {
    use crate::info::{PixelFormat, VideoStreamInfo};
    VideoStreamInfo {
        index: 0,
        codec: VideoCodec::H264,
        duration: Some(Duration::from_secs(1)),
        exact_duration: None,
        codec_profile: VideoCodecProfile::H264Main,
        width: 64,
        height: 64,
        picture: mondrian_core::PictureStreamMetadata::default(),
        frame_rate: Rational::new(25, 1),
        frame_rate_proven: true,
        source_timecode: None,
        production: Default::default(),
        pixel_format: PixelFormat::Yuv420p,
        pixel_format_proven: true,
        color_range: DecodedVideoRange::Limited,
        color_interpretation: mondrian_core::DetectedColorInterpretation::decoder_unavailable(),
        color_metadata: None,
        color_metadata_hints: Vec::new(),
        hdr_metadata: Vec::new(),
        camera_raw: None,
        bit_depth: 8,
        has_alpha: false,
        avg_bitrate: 1,
        total_frames: Some(25),
    }
}

#[test]
fn reduced_representation_materializes_the_reduced_raster_not_the_source_raster() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-reduced.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    clear_thread_local_preview_decode_session();
    let fingerprint = MediaFileFingerprint::capture(&path);
    let source = crate::preview::PreviewDecodeSource::from_probed_stream(
        path.as_path(),
        fingerprint,
        &reduced_test_stream(),
    )
    .expect("valid reduced source");
    let color = test_source_color();
    let half_key = crate::preview::PreviewDecodeKey::new(
        source,
        SourceSampleTarget::covering(TimelineTime::new(10, 25).expect("frame 10")),
        crate::preview::PreviewDecodeRepresentation::Reduced {
            divisor: NonZeroU32::new(2).expect("divisor"),
        },
        color,
    )
    .expect("valid reduced key");
    let request = crate::preview::PreviewDecodeRequest::from_key(
        &half_key,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
    );
    let outcome =
        decode_preview_frame_cancellable(request, || false).expect("reduced decode must succeed");
    let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
        panic!("reduced decode must return an RGBA frame");
    };
    assert_eq!(
        (frame.width, frame.height),
        (32, 32),
        "a Reduced(2) representation must materialize the reduced raster, never the 64x64 source raster"
    );
    clear_thread_local_preview_decode_session();
}

#[test]
fn full_and_reduced_representations_decode_independently_from_the_same_source() {
    const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("h264-full-reduced.mp4");
    std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
    let mut context = PreviewDecodeSessionContext::new();
    let fingerprint = MediaFileFingerprint::capture(&path);

    let key_for = |representation: crate::preview::PreviewDecodeRepresentation, frame: usize| {
        let source = crate::preview::PreviewDecodeSource::from_probed_stream(
            path.as_path(),
            fingerprint,
            &reduced_test_stream(),
        )
        .expect("valid source");
        crate::preview::PreviewDecodeKey::new(
            source,
            SourceSampleTarget::covering(
                TimelineTime::new(i64::try_from(frame).expect("frame in range"), 25)
                    .expect("frame"),
            ),
            representation,
            test_source_color(),
        )
        .expect("valid key")
    };

    for (index, (representation, expected)) in [
        (
            crate::preview::PreviewDecodeRepresentation::NativeCpu,
            (64, 64),
        ),
        (
            crate::preview::PreviewDecodeRepresentation::Reduced {
                divisor: NonZeroU32::new(2).expect("divisor"),
            },
            (32, 32),
        ),
        (
            crate::preview::PreviewDecodeRepresentation::Reduced {
                divisor: NonZeroU32::new(4).expect("divisor"),
            },
            (16, 16),
        ),
        (
            crate::preview::PreviewDecodeRepresentation::NativeCpu,
            (64, 64),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let key = key_for(representation, index + 10);
        let request = crate::preview::PreviewDecodeRequest::from_key(
            &key,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
        );
        let outcome = context
            .decode_cancellable(request, || false)
            .unwrap_or_else(|error| panic!("representation {index} must decode: {error}"));
        let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
            panic!("representation {index} must return an RGBA frame");
        };
        assert_eq!(
            frame.diagnostics.session_disposition,
            if index == 0 {
                PreviewDecodeSessionDisposition::Opened
            } else {
                PreviewDecodeSessionDisposition::Reused
            },
            "materialization representation changes must not reopen the compressed-stream decoder"
        );
        assert_eq!(
            (frame.width, frame.height),
            expected,
            "representation {index} materialized the wrong raster"
        );
    }
}

#[test]
fn compact_yuva12_retains_four_strided_planes_and_scaled_coverage() {
    use ffmpeg::util::format::pixel::Pixel;
    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::YUVA444P12LE, 5, 3);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for plane in 0..4 {
        let stride = decoded.stride(plane);
        for y in 0..3 {
            for x in 0..5 {
                let code = if plane == 3 {
                    2048u16
                } else {
                    257 + (plane * 901 + y * 13 + x) as u16
                };
                decoded.data_mut(plane)[y * stride + x * 2..y * stride + x * 2 + 2]
                    .copy_from_slice(&code.to_le_bytes());
            }
        }
    }
    let luma_pointer = decoded.data(0).as_ptr();
    for (width, height) in [(5, 3), (3, 2)] {
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::PRORES,
            None,
        );
        let frame = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::CompactCpuYuv,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            width,
            height,
            Path::new("synthetic-yuva12.mov"),
            test_source_color(),
        )
        .expect("retain YUVA planes without an RGB conversion");
        let PreviewDecodedFramePayload::CpuYuv(frame) = frame else {
            panic!("compact YUVA")
        };
        assert_eq!(
            frame.surface_format(),
            DecodedVideoSurfaceFormat::Yuva444p12le
        );
        assert_eq!(frame.sample_format, crate::CpuYuvSampleFormat::Unorm16Lsb12);
        assert_eq!((frame.chroma_width, frame.chroma_height), (width, height));
        if width == 5 {
            assert_eq!(
                frame.luma_plane().data().as_ptr(),
                luma_pointer,
                "retain decoder storage"
            );
        }
        let alpha = frame.alpha_plane().expect("straight alpha plane");
        for y in 0..height as usize {
            for x in 0..width as usize {
                let start = y * alpha.bytes_per_row() as usize + x * 2;
                assert_eq!(
                    u16::from_le_bytes(alpha.data()[start..start + 2].try_into().unwrap()),
                    2048
                );
            }
        }
        let visible_plane_bytes = width as usize * height as usize * 2;
        assert!(
            frame.retained_bytes() >= 4 * visible_plane_bytes,
            "charge all retained allocations"
        );
        assert_eq!(frame.diagnostics.stage_durations.rgba_copy_us, 0);
        if width == 5 {
            assert_eq!(frame.diagnostics.stage_durations.swscale_us, 0);
        }
    }
}

#[test]
fn compact_yuva12_rejects_invalid_visible_alpha_and_ignores_padding() {
    use ffmpeg::util::format::pixel::Pixel;
    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::YUVA444P12LE, 3, 2);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for plane in 0..4 {
        let stride = decoded.stride(plane);
        decoded.data_mut(plane).fill(0xff);
        for y in 0..2 {
            for x in 0..3 {
                let code = if plane == 3 { 4095_u16 } else { 2048_u16 };
                let start = y * stride + x * 2;
                decoded.data_mut(plane)[start..start + 2].copy_from_slice(&code.to_le_bytes());
            }
        }
    }
    let materialize = |decoded: &ffmpeg::util::frame::video::Video| {
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::PRORES,
            None,
        );
        materialize_decoded_frame(
            decoded,
            PreviewDecodeRepresentation::CompactCpuYuv,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            3,
            2,
            Path::new("invalid-alpha.mov"),
            test_source_color(),
        )
    };
    materialize(&decoded).expect("padding is not coverage");
    let start = decoded.stride(3) + 4;
    for invalid in [4096_u16, u16::MAX] {
        decoded.data_mut(3)[start..start + 2].copy_from_slice(&invalid.to_le_bytes());
        let error = materialize(&decoded).expect_err("coverage must fail closed");
        assert!(matches!(error, MondrianError::DecodeFailed { reason, .. }
            if reason.contains("pixel 5") && reason.contains("exceeds 4095")));
    }
}

#[test]
fn cpu_yuva12_uses_encoded_float_without_clipping_transparent_color() {
    use ffmpeg::util::format::pixel::Pixel;
    let mut decoded = ffmpeg::util::frame::video::Video::new(Pixel::YUVA444P12LE, 3, 2);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for (plane, values) in [
        [2001_u16, 2001, 3761],
        [4095, 2049, 2048],
        [0, 2047, 2048],
        [0, 2048, 4095],
    ]
    .into_iter()
    .enumerate()
    {
        let stride = decoded.stride(plane);
        decoded.data_mut(plane).fill(0xff);
        for y in 0..2 {
            for x in 0..3 {
                let value = values[if y == 0 { x } else { 2 - x }];
                let start = y * stride + x * 2;
                decoded.data_mut(plane)[start..start + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    for (source, encoding) in [
        (test_source_color(), DecodedRgbaEncoding::SourceEncodedRgb),
        (
            PreviewSourceColorContract::automatic(
                ColorSpace::LinearRec709,
                DecodedVideoRange::Limited,
            ),
            DecodedRgbaEncoding::SourceLinearRgb,
        ),
    ] {
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::PlaybackCursor,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::PRORES,
            None,
        );
        let payload = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut None,
            &mut None,
            &mut None,
            3,
            2,
            Path::new("unbounded-yuva12.mov"),
            source,
        )
        .expect("CPU consumer retains source-encoded Float32");
        let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
            panic!("encoded Float32")
        };
        assert_eq!(frame.color_contract.encoding, encoding);
        let rgba = frame.rgba();
        // Independent limited-range BT.709 reference for [2001,4095,0].
        let y = (2001.0_f64 - 256.0) / 3504.0;
        let cb = (4095.0_f64 - 2048.0) / 3584.0;
        let cr = -2048.0_f64 / 3584.0;
        let expected = [
            y + 1.5748 * cr,
            y - 0.18732427 * cb - 0.46812427 * cr,
            y + 1.8556 * cb,
        ];
        for (actual, expected) in rgba[..3].iter().zip(expected) {
            assert!((f64::from(*actual) - expected).abs() < 1.0e-6);
        }
        assert!(rgba[0] < 0.0 && rgba[2] > 1.0);
        assert_eq!(rgba[3], 0.0);
        assert_eq!(rgba[7], 2048.0 / 4095.0);
        assert_eq!(rgba[11], 1.0);
        assert_eq!(rgba.len(), 3 * 2 * 4);
        for x in 0..3 {
            assert_eq!(
                &rgba[(3 + x) * 4..(4 + x) * 4],
                &rgba[(2 - x) * 4..(3 - x) * 4]
            );
        }
    }
}

#[test]
fn unsupported_alpha_yuv_refuses_loss_before_scaler_for_encoded_and_linear_sources() {
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUVA420P, 2, 2);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for color in [ColorSpace::Rec709, ColorSpace::LinearRec709] {
        let source =
            PreviewSourceColorContract::new(color, DecodedVideoRangeContract::OverrideLimited);
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::PRORES,
            None,
        );
        let mut scaler = None;
        let error = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut scaler,
            &mut None,
            &mut None,
            2,
            2,
            Path::new("unsupported-alpha-yuv.mov"),
            source,
        )
        .expect_err("unsupported YUV alpha must not silently become opaque");
        assert!(error.to_string().contains("alpha-bearing YUV"));
        assert!(scaler.is_none(), "alpha refusal precedes scaler allocation");
    }
}

#[test]
fn scene_linear_yuv_preserves_matrix_range_and_float_rgb_without_metadata_guesses() {
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::YUV444P, 2, 2);
    decoded.set_color_space(ffmpeg::util::color::Space::BT709);
    decoded.set_color_range(ffmpeg::util::color::Range::MPEG);
    for plane in 0..3 {
        let stride = decoded.stride(plane);
        decoded.data_mut(plane).fill(0xe7);
        for y in 0..2 {
            for x in 0..2 {
                decoded.data_mut(plane)[y * stride + x] = if plane == 0 {
                    [16, 235, 0, 255][y * 2 + x]
                } else {
                    128
                };
            }
        }
    }
    let source =
        PreviewSourceColorContract::automatic(ColorSpace::LinearRec709, DecodedVideoRange::Unknown);
    let mut plan = PreviewHardwareDecodePlan::resolve(
        PreviewHardwareDecodeRequest::Auto,
        PreviewDecodeAccessMode::RandomAccessStillFrame,
        PreviewDecodeBackend::Software,
        ffmpeg::codec::Id::H264,
        None,
    );
    let payload = materialize_decoded_frame(
        &decoded,
        PreviewDecodeRepresentation::NativeCpu,
        &mut plan,
        &mut None,
        &mut None,
        &mut None,
        2,
        2,
        Path::new("linear-yuv.mov"),
        source,
    )
    .expect("linear transfer is independent of real YCbCr matrix/range");
    let PreviewDecodedFramePayload::CpuFloat(frame) = payload else {
        panic!("YUV must retain Float32")
    };
    assert_eq!(frame.color_contract.source, source);
    assert_eq!(
        frame.color_contract.encoding,
        DecodedRgbaEncoding::SourceLinearRgb
    );
    assert_eq!(
        frame.color_contract.applied_matrix,
        DecodedVideoMatrix::Bt709
    );
    assert_eq!(
        frame.color_contract.applied_range,
        DecodedVideoRange::Limited
    );
    for (actual, expected) in
        frame.rgba().chunks_exact(4).zip([0.0_f64, 1.0, -16.0 / 219.0, 239.0 / 219.0])
    {
        for channel in &actual[..3] {
            assert!((f64::from(*channel) - expected).abs() < 1.0e-6);
        }
        assert_eq!(actual[3], 1.0);
    }
    for missing_matrix in [true, false] {
        decoded.set_color_space(if missing_matrix {
            ffmpeg::util::color::Space::Unspecified
        } else {
            ffmpeg::util::color::Space::BT709
        });
        decoded.set_color_range(if missing_matrix {
            ffmpeg::util::color::Range::MPEG
        } else {
            ffmpeg::util::color::Range::Unspecified
        });
        let mut scaler = None;
        let error = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut scaler,
            &mut None,
            &mut None,
            2,
            2,
            Path::new("linear-yuv-missing-metadata.mov"),
            source,
        )
        .expect_err("linear interpretation cannot authorize missing YCbCr sampling facts");
        assert!(error.to_string().contains(if missing_matrix {
            "matrix is unspecified"
        } else {
            "range is unspecified"
        }));
        assert!(scaler.is_none());
    }
}

#[test]
fn scene_linear_integer_rgb_rejects_invalid_signed_stride_before_plane_access() {
    let mut decoded =
        ffmpeg::util::frame::video::Video::new(ffmpeg::util::format::pixel::Pixel::RGB24, 3, 2);
    // SAFETY: this test exclusively owns the allocated AVFrame. Its buffer
    // remains intact; only the row declaration changes and is restored below.
    let original_stride = unsafe { (*decoded.as_ptr()).linesize[0] };
    assert!(original_stride >= 9);
    for invalid_stride in [-original_stride, 0, 8] {
        // SAFETY: exclusive frame owner; this does not change the AVBuffer.
        unsafe {
            (*decoded.as_mut_ptr()).linesize[0] = invalid_stride;
        }
        let mut plan = PreviewHardwareDecodePlan::resolve(
            PreviewHardwareDecodeRequest::Auto,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewDecodeBackend::Software,
            ffmpeg::codec::Id::PPM,
            None,
        );
        let mut scaler = None;
        let result = materialize_decoded_frame(
            &decoded,
            PreviewDecodeRepresentation::NativeCpu,
            &mut plan,
            &mut scaler,
            &mut None,
            &mut None,
            3,
            2,
            Path::new("invalid-rgb-stride.ppm"),
            PreviewSourceColorContract::new(
                ColorSpace::LinearRec709,
                DecodedVideoRangeContract::OverrideFull,
            ),
        );
        // SAFETY: restore the original valid declaration before any assertion.
        unsafe {
            (*decoded.as_mut_ptr()).linesize[0] = original_stride;
        }
        let error = result
            .expect_err("invalid signed rows must be refused without constructing a plane slice");
        assert!(
            error.to_string().contains("integer RGB row"),
            "{invalid_stride}: {error}"
        );
        assert!(scaler.is_none());
    }
}

#[test]
fn external_rgba8_backend_defers_linear_yuv_to_in_process_materialization() {
    let source = PreviewSourceColorContract::new(
        ColorSpace::LinearRec709,
        DecodedVideoRangeContract::OverrideLimited,
    );
    // Complete valid YUV metadata makes this a carrier capability test. The
    // pre-canceled callback also prevents the old helper path spawning a child.
    let result = super::external_decode::try_decode_with_external_ffmpeg_cpu_rgba(
        Path::new("linear-yuv-no-external-helper.mov"),
        Some(0),
        SourceSampleTarget::covering(TimelineTime::ZERO),
        ffmpeg::Rational::new(1, 25),
        2,
        2,
        source,
        ffmpeg::util::format::pixel::Pixel::YUV444P,
        ffmpeg::util::color::Space::BT709,
        ffmpeg::util::color::Range::MPEG,
        &|| true,
    );
    assert!(
        result.is_none(),
        "RGBA8 helper must decline a linear/F32 carrier before process admission"
    );
}

#[test]
fn external_rgba8_backend_defers_non_rgb_physical_float_without_quantization() {
    let format = ffmpeg::util::format::pixel::Pixel::GRAYF32LE;
    let descriptor = unsafe { &*format.descriptor().unwrap().as_ptr() };
    assert_ne!(
        descriptor.flags & ffmpeg::ffi::AV_PIX_FMT_FLAG_FLOAT as u64,
        0
    );
    assert_eq!(
        descriptor.flags & ffmpeg::ffi::AV_PIX_FMT_FLAG_RGB as u64,
        0
    );
    // Encoded transfer and complete YUV sampling facts would otherwise admit
    // the RGBA8 helper before the strict physical-float materializer is reached.
    // Pre-cancellation keeps even the old route from starting a child process.
    let result = super::external_decode::try_decode_with_external_ffmpeg_cpu_rgba(
        Path::new("physical-float-no-external-helper.mov"),
        Some(0),
        SourceSampleTarget::covering(TimelineTime::ZERO),
        ffmpeg::Rational::new(1, 25),
        2,
        2,
        test_source_color(),
        format,
        ffmpeg::util::color::Space::BT709,
        ffmpeg::util::color::Range::MPEG,
        &|| true,
    );
    assert!(
        result.is_none(),
        "physical FLOAT storage cannot enter an external RGBA8 conversion"
    );
}
