//! Official Retimer through public authoring and the original NLE executors.
use super::*;
use mondrian_core::automation::AnimationParameterAddress;
use mondrian_core::{ClipId, EffectId};

// Explicit supported fixture grid; independent of project defaults.
const RATE: Rational = Rational::FPS_50;
const EXPOSURE_END_FRAME: i64 = 8;
const SIDE: u32 = 16;
const SOURCE_FRAMES: i64 = 12;
const TRIM_IN: i64 = 2;
const TRIM_OUT: i64 = 8;
const PLACEMENT: i64 = 17;
const CHECK_FRAMES: [i64; 2] = [PLACEMENT + 2, PLACEMENT + 4];
// Persisted host parameter identities, independent of labels and default values.
const MODE: &str = "openfx.host.retimer.mapping";
const SOURCE_FRAME: &str = "openfx.host.retimer.source_frame";

fn effect(state: &AppState, clip: ClipId, id: EffectId) -> mondrian_effects::EffectNode {
    state
        .active_sequence()
        .unwrap()
        .find_clip(clip)
        .unwrap()
        .effects
        .iter()
        .find(|node| node.id == id)
        .unwrap()
        .clone()
}

fn parameter_address(
    state: &AppState,
    clip: ClipId,
    id: EffectId,
    schema_id: &str,
) -> AnimationParameterAddress {
    // Clip placement namespaces adapter paths; schema identity remains stable.
    let node = effect(state, clip, id);
    let parameter = mondrian_core::ParameterId::new(schema_id).unwrap();
    node.properties
        .unique_address_for_parameter_id(&parameter)
        .expect("one stable host parameter binding")
}

fn set_value(
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    schema_id: &str,
    value: PropertyValue,
) {
    let parameter = parameter_address(state, clip, id, schema_id);
    let node = effect(state, clip, id);
    let property = node.properties.property_by_address(&parameter).unwrap().1;
    // Public actions reject no-op edits. Ensure the requested static value
    // independently of the definition default before dispatching a change.
    if !property.is_animated() && property.static_value() == &value {
        return;
    }
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::SetParameterValue(Box::new(
                VisualEffectSetParameterValuePayload {
                    clip_id: clip,
                    effect_id: id,
                    write: ParameterValueWrite::Value { parameter, value },
                },
            )))
            .into_external_action(),
        )
        .unwrap();
}

fn animate(
    state: &mut AppState,
    clip: ClipId,
    id: EffectId,
    parameter: AnimationParameterAddress,
    points: &[(i64, f64)],
) {
    for &(frame, value) in points {
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(Box::new(
                    VisualEffectEditNumericCurvePayload {
                        clip_id: clip,
                        effect_id: id,
                        parameter: parameter.clone(),
                        edit: ClipCurveEditPayload::Upsert {
                            keyframe_id: None,
                            point: ClipCurveAuthorPoint {
                                time: TimelineTime::new(frame * RATE.den, RATE.num).unwrap(),
                                value: AnimationChannelValue::Number(value),
                            },
                        },
                    },
                )))
                .into_external_action(),
            )
            .unwrap();
    }
    let node = effect(state, clip, id);
    let keys = node
        .properties
        .property_by_address(&parameter)
        .unwrap()
        .1
        .channel(0)
        .unwrap()
        .keyframes();
    assert_eq!(keys.len(), points.len());
    assert!(
        keys.iter().all(|key| key.interp_in == KeyframeInterpolation::Linear
            && key.interp_out == KeyframeInterpolation::Linear)
    );
}

fn verify(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &[mondrian_renderer::CpuColorFrame],
    frame: i64,
    mapped: f64,
) -> mondrian_core::EffectProcessorOwnerId {
    let floor = mapped.floor() as usize;
    verify_source_pair(runtime, state, sources, frame, mapped, [floor, floor + 1])
}

fn verify_source_pair(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &[mondrian_renderer::CpuColorFrame],
    frame: i64,
    mapped: f64,
    media_frames: [usize; 2],
) -> mondrian_core::EffectProcessorOwnerId {
    let authored =
        serde_json::to_value(&state.active_sequence().unwrap().video_tracks[0].clips[0]).unwrap();
    let (preview, feedback) = acquire_working(runtime, state, frame);
    let floor = mapped.floor() as usize;
    let blend = (mapped - mapped.floor()) as f32;
    let left = sources[media_frames[0]].rgba_f32();
    let right = sources[media_frames[1]].rgba_f32();
    let pixels = preview.rgba_f32();
    assert_eq!(pixels.data.len(), (SIDE * SIDE) as usize);
    for (index, actual) in pixels.data.iter().enumerate() {
        for channel in 0..3 {
            let a =
                left.data[index][channel] * 2.0_f32.powf(floor as f32 / EXPOSURE_END_FRAME as f32);
            let b = right.data[index][channel]
                * 2.0_f32.powf((floor + 1) as f32 / EXPOSURE_END_FRAME as f32);
            let expected = a + blend * (b - a);
            assert!((actual[channel] - expected).abs() < 2e-5,
                "output={frame}, source={mapped}, media={media_frames:?}, pixel={index}, channel={channel}: actual={actual:?}, expected={expected}");
        }
        assert_eq!(actual[3], 1.0);
    }
    let exported = mondrian_export::queue::export_visual_frame_validation(
        &working_snapshot(state),
        frame,
        state.active_sequence().unwrap().settings.resolution,
    )
    .unwrap();
    if preview != exported.working_frame {
        let actual = preview.rgba_f32();
        let expected = exported.working_frame.rgba_f32();
        let mismatch = actual.data.iter().zip(&expected.data).position(|(a, b)| a != b);
        panic!(
            "actual Preview/Export working-image parity at {frame} mapped to {mapped}; preview {:?} {:?}, export {:?} {:?}, first differing pixel {mismatch:?}, Preview runtime scale {:?}",
            preview.descriptor(),
            actual.sampling,
            exported.working_frame.descriptor(),
            expected.sampling,
            state.playback_preview_resolution_scale(),
        );
    }
    assert_eq!(feedback.len(), 1);
    let receipt = feedback.iter().next().unwrap();
    assert_ne!(receipt.feedback.snapshot.native_owner(), 0);
    assert_eq!(
        serde_json::to_value(&state.active_sequence().unwrap().video_tracks[0].clips[0]).unwrap(),
        authored,
        "neither execution path may edit the canonical Clip"
    );
    receipt.feedback.owner
}

struct Fixture {
    state: AppState,
    sources: Vec<mondrian_renderer::CpuColorFrame>,
    clip: ClipId,
    id: EffectId,
    kind: mondrian_effects::EffectType,
    preferences: PathBuf,
    directory: tempfile::TempDir,
}

fn working_snapshot(state: &AppState) -> mondrian_export::preset::TimelineExportSnapshot {
    let sequence = state.active_sequence().unwrap();
    let end_frame_exclusive = sequence
        .total_duration()
        .unwrap()
        .to_frame_position(
            sequence.settings.frame_rate,
            mondrian_core::FrameRounding::Ceil,
        )
        .unwrap()
        .frame;
    crate::app::exporting::capture_timeline_export_snapshot(
        state,
        sequence.clone(),
        vec![],
        mondrian_export::preset::TimelineExportRange::WorkArea {
            start_frame: 0,
            end_frame_exclusive,
        },
        false,
    )
    .unwrap()
}

fn prepare_fixture() -> Fixture {
    prepare_fixture_with_media(|frame| [48 + frame * 12, 112 + frame * 2, 144 - frame * 2])
}

fn register_fixture() -> (PathBuf, mondrian_effects::EffectType) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_RETIMER_REFERENCE_BINARY").unwrap());
    assert_eq!(
        crate::app::packaged_worker::discover_openfx_worker().unwrap(),
        helper
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let plugin = inspection.unique_plugin("net.sf.openfx.retimer").unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_version(
        &helper,
        &inspection,
        plugin,
        crate::openfx_host::OpenFxContext::Retimer,
    )
    .unwrap();
    (binary, kind)
}

pub(super) fn add_identity_retimer_fixture(
    state: &mut AppState,
    clip: ClipId,
    preferences: &std::path::Path,
) -> EffectId {
    let (binary, kind) = register_fixture();
    install_temporal_plugin_catalog(
        state,
        &binary,
        &kind,
        preferences,
        crate::openfx_host::OpenFxContext::Retimer,
    );
    let id = state.add_effect_to_clip(clip, kind).unwrap();
    set_value(
        state,
        clip,
        id,
        MODE,
        PropertyValue::Enum("identity".into()),
    );
    id
}

fn prepare_fixture_with_media(values: impl Fn(u8) -> [u8; 3]) -> Fixture {
    ensure_test_ocio_loaded();
    let (binary, kind) = register_fixture();
    let initial_definition = mondrian_effects::effect_definition(&kind).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let raw = directory.path().join("source.y4m");
    let source = directory.path().join("source.mkv");
    let mut media = format!(
        "YUV4MPEG2 W{SIDE} H{SIDE} F{}:{} Ip A1:1 C444 XCOLORRANGE=LIMITED\n",
        RATE.num, RATE.den
    )
    .into_bytes();
    for frame in 0..SOURCE_FRAMES as u8 {
        media.extend_from_slice(b"FRAME\n");
        for value in values(frame) {
            media.extend(std::iter::repeat_n(value, (SIDE * SIDE) as usize));
        }
    }
    std::fs::write(&raw, media).unwrap();
    let ffmpeg = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let encoded = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&raw)
        .args([
            "-c:v",
            "ffv1",
            "-level",
            "3",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
            "-an",
        ])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        encoded.status.success(),
        "{}",
        String::from_utf8_lossy(&encoded.stderr)
    );
    let info = mondrian_media::probe_media_info(&source).unwrap();
    assert_eq!(info.primary_video().unwrap().frame_rate, RATE);
    let mut state = AppState::new();
    pin_standard_execution_resources(&mut state);
    state
        .create_new_project_at(
            directory.path().join("retimer.mdp"),
            "Retimer media",
            SIDE,
            SIDE,
            RATE,
        )
        .unwrap();
    let asset = commit_preview_test_media(state.asset_library().unwrap(), source, info);
    let sequence = state.active_sequence().unwrap();
    state
        .dispatch_action(
            ProductAction::Timeline(TimelineProductAction::PlaceAsset(
                TimelineDropAssetPayload {
                    asset_id: asset,
                    target_track_id: sequence.video_tracks[0].id,
                    position: FramePosition::new(0, sequence.time_base()),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let clip = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    let preferences = directory.path().join("preferences.json");
    install_temporal_plugin_catalog(
        &mut state,
        &binary,
        &kind,
        &preferences,
        crate::openfx_host::OpenFxContext::Retimer,
    );
    assert!(
        !Arc::ptr_eq(
            &initial_definition,
            &mondrian_effects::effect_definition(&kind).unwrap()
        ),
        "public Catalog installs a fresh definition"
    );
    // No Retimer or upstream effect participates in these independent source images.
    let sources: Vec<_> = (0..SOURCE_FRAMES)
        .map(|frame| {
            mondrian_export::queue::export_visual_frame_validation(
                &working_snapshot(&state),
                frame,
                state.active_sequence().unwrap().settings.resolution,
            )
            .unwrap()
            .working_frame
        })
        .collect();
    assert!(
        sources.windows(2).all(|frames| frames[0] != frames[1]),
        "actual source pictures distinguish all controlled frame instants"
    );
    let correction_id = state
        .add_effect_to_clip(clip, mondrian_effects::EffectType::BasicCorrection)
        .unwrap();
    let correction = effect(&state, clip, correction_id);
    let exposure = mondrian_effects::EffectType::BasicCorrection.parameter_id("exposure").unwrap();
    let address = correction
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &exposure)
        .unwrap()
        .1
        .address();
    animate(
        &mut state,
        clip,
        correction.id,
        address,
        &[(0, 0.0), (EXPOSURE_END_FRAME, 1.0)],
    );
    let id = state.add_effect_to_clip(clip, kind.clone()).unwrap();
    Fixture {
        directory,
        state,
        sources,
        clip,
        id,
        kind,
        preferences,
    }
}

fn restore_project(
    saved_path: PathBuf,
    preferences_path: &std::path::Path,
    kind: &mondrian_effects::EffectType,
) -> AppState {
    let installed = mondrian_effects::effect_definition(kind).unwrap();
    let mut reopened = AppState::new();
    pin_standard_execution_resources(&mut reopened);
    let preferences =
        crate::app_ui::preferences_store::load_app_ui_preferences_from(preferences_path);
    assert_eq!(preferences.installed_openfx_bundles.len(), 1);
    assert_eq!(
        preferences.installed_openfx_bundles[0].context,
        crate::openfx_host::OpenFxContext::Retimer
    );
    let generation = reopened.project_author_generation();
    reopened.schedule_openfx_catalog_restore(preferences.installed_openfx_bundles);
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        reopened.poll_openfx_catalog();
        if mondrian_effects::effect_definition(kind)
            .is_some_and(|current| !Arc::ptr_eq(&current, &installed))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cold Retimer Catalog restore did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(reopened.take_completed_openfx_installs().is_empty());
    assert_eq!(reopened.project_author_generation(), generation);
    reopened.open_project_file(saved_path).unwrap();
    reopened
}

#[test]
#[ignore = "requires normal Product, official Retimer, FFmpeg, OCIO and the headless Viewer adapter"]
fn official_retimer_timed_playback_keeps_current_presentation_authority() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let Fixture { directory, mut state, sources, clip, id, kind, .. } = prepare_fixture();
    state
        .dispatch_action(
            ProductAction::Viewer(ViewerProductAction::SetPreviewResolutionScale(
                ViewerSetPreviewResolutionScalePayload { scale: 1. },
            ))
            .into_external_action(),
        )
        .unwrap();
    set_value(
        &mut state,
        clip,
        id,
        MODE,
        PropertyValue::Enum("custom".into()),
    );
    let address = parameter_address(&state, clip, id, SOURCE_FRAME);
    let last_frame = SOURCE_FRAMES - 1;
    animate(
        &mut state,
        clip,
        id,
        address,
        &[(0, 0.5), (last_frame, 6.5)],
    );
    qualify_temporal_playback(&mut state, &kind, last_frame);
    // The real Viewer observes hardware capacity and can reduce source
    // sampling. Compare the independent CPU images at the same full raster.
    pin_standard_execution_resources(&mut state);
    assert_eq!(
        state.playback_preview_resolution_scale(),
        mondrian_playback::PreviewResolutionScale::Full
    );
    with_preview_runtime(|runtime| {
        for frame in [2, 4, last_frame] {
            let mapped = 0.5 + 6.0 * frame as f64 / last_frame as f64;
            verify(runtime, &mut state, &sources, frame, mapped);
        }
    });
    state.close_project().unwrap();
    drop(state);
    drop(directory);
}

#[test]
#[ignore = "requires normal Product, unmodified SDK Retimer, FFmpeg and OCIO; real NLE working output"]
fn official_retimer_real_media_preview_export_working_frames_and_project_history() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let Fixture {
        directory,
        mut state,
        sources,
        clip,
        id,
        kind,
        preferences,
    } = prepare_fixture();
    let saved_path = directory.path().join("saved.mdp");
    let (author, old_owner) = with_preview_runtime(|runtime| {
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("identity".into()),
        );
        for frame in [2, 4, 2] {
            verify(runtime, &mut state, &sources, frame, frame as f64);
        }
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("custom".into()),
        );
        set_value(
            &mut state,
            clip,
            id,
            SOURCE_FRAME,
            PropertyValue::Double(0.0),
        );
        verify(runtime, &mut state, &sources, 5, 0.0);
        set_value(
            &mut state,
            clip,
            id,
            SOURCE_FRAME,
            PropertyValue::Double(3.5),
        );
        for frame in [2, 4, 2] {
            verify(runtime, &mut state, &sources, frame, 3.5);
        }
        set_value(
            &mut state,
            clip,
            id,
            SOURCE_FRAME,
            PropertyValue::Double(0.0),
        );
        verify(runtime, &mut state, &sources, 4, 0.0);
        assert!(state.undo_timeline().unwrap());
        verify(runtime, &mut state, &sources, 4, 3.5);
        assert!(state.redo_timeline().unwrap());
        verify(runtime, &mut state, &sources, 4, 0.0);
        assert!(state.undo_timeline().unwrap());
        verify(runtime, &mut state, &sources, 4, 3.5);
        let address = parameter_address(&state, clip, id, SOURCE_FRAME);
        animate(&mut state, clip, id, address, &[(0, 1.0), (4, 9.0)]);
        for frame in [2, 1, 2] {
            verify(
                runtime,
                &mut state,
                &sources,
                frame,
                1.0 + 2.0 * frame as f64,
            );
        }
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("identity".into()),
        );
        verify(runtime, &mut state, &sources, 4, 4.0);
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("custom".into()),
        );
        let owner = verify(runtime, &mut state, &sources, 2, 5.0);
        let author =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap();
        state.save_project_file_as(saved_path.clone()).unwrap();
        (author, owner)
    });
    state.close_project().unwrap();
    drop(state);
    let mut reopened = restore_project(saved_path, &preferences, &kind);
    assert_eq!(
        serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip).unwrap()).unwrap(),
        author
    );
    with_preview_runtime(|runtime| {
        for frame in [2, 1, 2] {
            let owner = verify(
                runtime,
                &mut reopened,
                &sources,
                frame,
                1.0 + 2.0 * frame as f64,
            );
            assert_ne!(
                owner, old_owner,
                "reopened processing has a fresh bank owner"
            );
            assert_eq!(
                serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip).unwrap())
                    .unwrap(),
                author
            );
        }
    });
    reopened.close_project().unwrap();
}

fn frame_time(frame: i64) -> TimelineTime {
    TimelineTime::new(frame * RATE.den, RATE.num).unwrap()
}

fn assert_placement(state: &AppState, clip: ClipId, rate: mondrian_core::TimeScale, origin: i64) {
    let node = state.active_sequence().unwrap().find_clip(clip).unwrap();
    assert_eq!(node.position, frame_time(PLACEMENT));
    assert_eq!(node.clip_time_in, frame_time(TRIM_IN));
    assert_eq!(node.duration, frame_time(TRIM_OUT - TRIM_IN));
    assert_eq!(node.source_time_scale(), rate);
    assert_eq!(node.source_origin(), frame_time(origin));
    assert_eq!(
        node.timeline_to_clip_time(frame_time(CHECK_FRAMES[0])).unwrap(),
        frame_time(4)
    );
    assert_eq!(
        node.timeline_to_clip_time(frame_time(CHECK_FRAMES[1])).unwrap(),
        frame_time(6)
    );
}

fn verify_cycle(
    runtime: &PreviewProductionRuntime<()>,
    state: &mut AppState,
    sources: &[mondrian_renderer::CpuColorFrame],
    mapped: [f64; 2],
    media: [[usize; 2]; 2],
) -> mondrian_core::EffectProcessorOwnerId {
    // Literal independent time witnesses, visited forward and then backward.
    for index in [0, 1] {
        verify_source_pair(
            runtime,
            state,
            sources,
            CHECK_FRAMES[index],
            mapped[index],
            media[index],
        );
    }
    verify_source_pair(
        runtime,
        state,
        sources,
        CHECK_FRAMES[0],
        mapped[0],
        media[0],
    )
}

#[test]
#[ignore = "requires normal Product, official Retimer, real FFV1/OCIO; placement/retime clocks"]
fn official_retimer_trim_move_forward_reverse_hold_preserves_input_clock_and_pts_boundary() {
    use mondrian_core::{SourceSampleTarget, TimeScale};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let Fixture {
        directory,
        mut state,
        sources,
        clip,
        id,
        kind,
        preferences,
    } = prepare_fixture();
    let grid = state.active_sequence().unwrap().time_base();
    for (edge, frame) in [
        (TimelineTrimPayloadEdge::Out, TRIM_OUT),
        (TimelineTrimPayloadEdge::In, TRIM_IN),
    ] {
        state
            .dispatch_action(crate::app::ui_actions::timeline_trim_clips_action(
                TimelineTrimClipsPayload {
                    clip_ids: vec![clip],
                    edge,
                    position: FramePosition::new(frame, grid),
                },
            ))
            .unwrap();
    }
    let track = state.active_sequence().unwrap().video_tracks[0].id;
    state
        .dispatch_action(crate::app::ui_actions::timeline_move_clip_action(
            TimelineMoveClipPayload {
                target_track_id: track,
                clip_id: clip,
                position: FramePosition::new(PLACEMENT, grid),
            },
        ))
        .unwrap();
    assert_placement(&state, clip, TimeScale::new(1, 1).unwrap(), 2);
    let saved_path = directory.path().join("retimed.mdp");
    let (author, old_owner) = with_preview_runtime(|runtime| {
        for (numerator, origin, identity_media, static_media) in [
            (3, 2, [[5, 6], [8, 9]], [[3, 5]; 2]),
            (-3, 11, [[7, 6], [4, 3]], [[9, 7]; 2]),
        ] {
            let rate = TimeScale::new(numerator, 2).unwrap();
            state
                .dispatch_action(crate::app::ui_actions::clip_set_rate_action(
                    ClipSetRatePayload { clip_id: clip, rate, include_linked: false },
                ))
                .unwrap();
            assert_placement(&state, clip, rate, origin);
            // SourceTime addresses Clip author frames first. The existing source
            // map then applies origin + rate * (requested_author - trimmed_in).
            // Forward warms Covering(8); reverse must subsequently read Before(8).
            let sample_at = if numerator > 0 {
                CHECK_FRAMES[1]
            } else {
                CHECK_FRAMES[0]
            };
            let expected = if numerator > 0 {
                SourceSampleTarget::covering(frame_time(8))
            } else {
                SourceSampleTarget::strict_predecessor(frame_time(8))
            };
            assert_eq!(
                state
                    .active_sequence()
                    .unwrap()
                    .find_clip(clip)
                    .unwrap()
                    .timeline_to_source_sample(frame_time(sample_at))
                    .unwrap(),
                expected
            );
            set_value(
                &mut state,
                clip,
                id,
                MODE,
                PropertyValue::Enum("identity".into()),
            );
            verify_cycle(runtime, &mut state, &sources, [4.0, 6.0], identity_media);
            set_value(
                &mut state,
                clip,
                id,
                MODE,
                PropertyValue::Enum("custom".into()),
            );
            set_value(
                &mut state,
                clip,
                id,
                SOURCE_FRAME,
                PropertyValue::Double(3.5),
            );
            verify_cycle(runtime, &mut state, &sources, [3.5; 2], static_media);
        }
        let reversed_author =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap();
        state
            .dispatch_action(crate::app::ui_actions::clip_hold_frame_action(
                ClipHoldFramePayload {
                    clip_id: clip,
                    sequence_time: FramePosition::new(CHECK_FRAMES[0], grid),
                },
            ))
            .unwrap();
        assert_placement(&state, clip, TimeScale::new(0, 1).unwrap(), 8);
        let held_author =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap();
        verify_cycle(runtime, &mut state, &sources, [3.5; 2], [[7, 7]; 2]);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap(),
            reversed_author
        );
        verify_cycle(runtime, &mut state, &sources, [3.5; 2], [[9, 7]; 2]);
        assert!(state.redo_timeline().unwrap());
        assert_eq!(
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap(),
            held_author
        );
        verify_cycle(runtime, &mut state, &sources, [3.5; 2], [[7, 7]; 2]);
        assert!(state.undo_timeline().unwrap());
        verify_cycle(runtime, &mut state, &sources, [3.5; 2], [[9, 7]; 2]);

        // Author within the actual trimmed interval. This independent curve is
        // f(t) = 0.5*t + 1.25 in native Clip-author frames, never Sequence frames.
        let address = parameter_address(&state, clip, id, SOURCE_FRAME);
        animate(&mut state, clip, id, address, &[(2, 2.25), (7, 4.75)]);
        verify_cycle(
            runtime,
            &mut state,
            &sources,
            [3.25, 4.25],
            [[9, 7], [7, 6]],
        );
        for (numerator, origin, media) in [(3, 2, [[3, 5], [5, 6]]), (-3, 11, [[9, 7], [7, 6]])] {
            let rate = TimeScale::new(numerator, 2).unwrap();
            state
                .dispatch_action(crate::app::ui_actions::clip_set_rate_action(
                    ClipSetRatePayload { clip_id: clip, rate, include_linked: false },
                ))
                .unwrap();
            assert_placement(&state, clip, rate, origin);
            verify_cycle(runtime, &mut state, &sources, [3.25, 4.25], media);
        }
        state
            .dispatch_action(crate::app::ui_actions::clip_hold_frame_action(
                ClipHoldFramePayload {
                    clip_id: clip,
                    sequence_time: FramePosition::new(CHECK_FRAMES[0], grid),
                },
            ))
            .unwrap();
        assert_placement(&state, clip, TimeScale::new(0, 1).unwrap(), 8);
        assert_eq!(
            state
                .active_sequence()
                .unwrap()
                .find_clip(clip)
                .unwrap()
                .timeline_to_source_sample(frame_time(CHECK_FRAMES[1]))
                .unwrap(),
            SourceSampleTarget::strict_predecessor(frame_time(8))
        );
        verify_cycle(runtime, &mut state, &sources, [3.25, 4.25], [[7, 7]; 2]);
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("identity".into()),
        );
        verify_cycle(runtime, &mut state, &sources, [4.0, 6.0], [[7, 7]; 2]);
        set_value(
            &mut state,
            clip,
            id,
            MODE,
            PropertyValue::Enum("custom".into()),
        );
        let owner = verify_cycle(runtime, &mut state, &sources, [3.25, 4.25], [[7, 7]; 2]);
        let author =
            serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap();
        state.save_project_file_as(saved_path.clone()).unwrap();
        (author, owner)
    });
    state.close_project().unwrap();
    drop(state);
    let mut reopened = restore_project(saved_path, &preferences, &kind);
    assert_eq!(
        serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip).unwrap()).unwrap(),
        author
    );
    assert_placement(&reopened, clip, TimeScale::new(0, 1).unwrap(), 8);
    assert_eq!(
        reopened
            .active_sequence()
            .unwrap()
            .find_clip(clip)
            .unwrap()
            .timeline_to_source_sample(frame_time(CHECK_FRAMES[1]))
            .unwrap(),
        SourceSampleTarget::strict_predecessor(frame_time(8))
    );
    with_preview_runtime(|runtime| {
        let owner = verify_cycle(runtime, &mut reopened, &sources, [3.25, 4.25], [[7, 7]; 2]);
        assert_ne!(
            owner, old_owner,
            "retimed reopened processing has a fresh bank owner"
        );
        assert_eq!(
            serde_json::to_value(reopened.active_sequence().unwrap().find_clip(clip).unwrap())
                .unwrap(),
            author
        );
    });
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires normal Product, official Retimer, real FFV1/OCIO; actual Source-wait cancellation"]
fn official_retimer_seek_cancels_actual_source_wait_and_recovers_without_stale_output() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let Fixture {
        mut state,
        sources,
        clip,
        id,
        kind,
        directory: _directory,
        ..
    } = prepare_fixture();
    set_value(
        &mut state,
        clip,
        id,
        MODE,
        PropertyValue::Enum("custom".into()),
    );
    let address = parameter_address(&state, clip, id, SOURCE_FRAME);
    animate(&mut state, clip, id, address, &[(0, 1.0), (3, 7.0)]);
    let authored = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    with_preview_runtime(|runtime| {
        // f(t) = 1 + 2*t in Clip-author frames. Each cancellation observes an
        // actual native Source wait; its successful successor must sample the
        // new mapped frame, including the original upstream exposure animation.
        for (frame, destination, mapped) in [(1, 2, 5.0), (2, 1, 3.0), (1, 2, 5.0)] {
            cancel_temporal_source_wait(runtime, &mut state, &kind, frame, destination, |state| {
                verify(runtime, state, &sources, destination, mapped);
            });
            assert_eq!(
                serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
                authored,
                "cancellation and recovery preserve canonical author state"
            );
        }
    });
    state.close_project().unwrap();
}

#[test]
#[ignore = "requires normal Product, official Retimer, FFV1/OCIO and actual Float32 EXR publication"]
fn official_retimer_public_export_publishes_frozen_float_exr_frames_without_clipping() {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{
        ExportOutputPolicy, ExportPreset, ImageSequenceFormat, TimelineExportRange,
    };
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    // Vary real YCbCr source pictures. Their interpreted working-space range
    // is not inferred from encoded gamut; explicit upstream controls below
    // provide the negative/HDR witnesses in that actual working space.
    let Fixture { mut state, sources, clip, id, directory, .. } =
        prepare_fixture_with_media(|frame| [96 + frame * 6, 48 + frame, 208 - frame]);
    set_value(
        &mut state,
        clip,
        id,
        MODE,
        PropertyValue::Enum("custom".into()),
    );
    let address = parameter_address(&state, clip, id, SOURCE_FRAME);
    animate(&mut state, clip, id, address, &[(0, 1.25), (3, 7.25)]);
    let primaries = state
        .add_effect_to_clip(clip, mondrian_effects::EffectType::ColorWheel)
        .unwrap();
    const OFFSET: [f32; 3] = [0.0, 1.25, -0.5];
    for (name, value) in [
        ("offset", glam::Vec3::from_array(OFFSET)),
        ("lift", glam::Vec3::ONE),
        ("gamma", glam::Vec3::ONE),
        ("gain", glam::Vec3::ONE),
    ] {
        let parameter = mondrian_effects::EffectType::ColorWheel.parameter_id(name).unwrap();
        set_value(
            &mut state,
            clip,
            primaries,
            parameter.as_str(),
            PropertyValue::Vec3(value),
        );
    }
    state
        .dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::Reorder(
                VisualEffectReorderPayload {
                    clip_id: clip,
                    effect_id: primaries,
                    placement: mondrian_timeline::EffectRelativePlacement::Before(id),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let authored_clip =
        serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap()).unwrap();
    let color_space = match sources[0].rgba_f32().color_space {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.frame_rate = mondrian_export::preset::ExportParameter::Explicit(RATE);
    preset.color_target = mondrian_export::preset::ExportColorTarget::Colorimetric(color_space);
    let output = directory.path().join("retimer.exrseq");
    let job_id = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset,
            sequence_id: None,
            range: TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 4 },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    // Export owns its admitted immutable author snapshot. A real subsequent
    // edit must affect the current project without rewriting the queued curve.
    set_value(
        &mut state,
        clip,
        id,
        MODE,
        PropertyValue::Enum("identity".into()),
    );
    let edited_author = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "actual EXR job did not settle: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    assert!(job.executed && job.completed_at.is_some() && job.terminal_evidence.is_some());
    assert!(job.artifact_publication.is_some());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["format"],
        serde_json::to_value(ImageSequenceFormat::OpenExrFloat).unwrap()
    );
    assert_eq!(
        manifest["frame_contract"],
        serde_json::to_value(mondrian_export::ExportFrameContract::FloatMasterRgba32).unwrap()
    );
    assert_eq!(manifest["frame_rate"], serde_json::to_value(RATE).unwrap());
    assert_eq!(
        manifest["color_space"],
        serde_json::to_value(color_space).unwrap()
    );
    assert_eq!(manifest["output_pixel_format"], "gbrapf32le");
    assert_eq!(manifest["alpha_association"], "premultiplied");
    assert_eq!(manifest["width"], SIDE);
    assert_eq!(manifest["height"], SIDE);
    let files = manifest["frames"].as_array().unwrap();
    let mapped_frames: [f64; 3] = [3.25, 5.25, 7.25];
    assert_eq!(files.len(), mapped_frames.len());
    assert_eq!(manifest["frame_count"], mapped_frames.len());
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), files.len() + 1);
    let mut saw_negative = false;
    let mut saw_hdr = false;
    let mut witnesses = Vec::new();
    for (index, (&mapped, entry)) in mapped_frames.iter().zip(files).enumerate() {
        assert_eq!(entry["index"], index);
        let name = entry["file_name"].as_str().unwrap();
        let path = output.join(name);
        assert_eq!(path.parent(), Some(output.as_path()));
        assert_eq!(entry["byte_len"], std::fs::metadata(&path).unwrap().len());
        let decoded = exr::prelude::read_all_flat_layers_from_file(&path).unwrap();
        assert_eq!(decoded.layer_data.len(), 1);
        let layer = &decoded.layer_data[0];
        assert_eq!(
            (layer.size.width(), layer.size.height()),
            (SIDE as usize, SIDE as usize)
        );
        assert_eq!(layer.channel_data.list.len(), 4);
        let channels: Vec<_> = ["R", "G", "B", "A"]
            .into_iter()
            .map(|name| {
                let channel = layer
                    .channel_data
                    .list
                    .iter()
                    .find(|channel| channel.name.to_string() == name)
                    .unwrap();
                assert_eq!(channel.sampling, exr::math::Vec2(1, 1));
                let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
                    panic!("actual {name} storage must remain Float32");
                };
                assert_eq!(samples.len(), (SIDE * SIDE) as usize);
                samples
            })
            .collect();
        let floor = mapped.floor() as usize;
        let left = sources[floor].rgba_f32();
        let right = sources[floor + 1].rgba_f32();
        assert_eq!(left.color_space, sources[0].rgba_f32().color_space);
        let blend = (mapped - mapped.floor()) as f32;
        for (pixel, &alpha) in channels[3].iter().enumerate() {
            for (channel, &offset) in OFFSET.iter().enumerate() {
                let a = left.data[pixel][channel]
                    * 2.0_f32.powf(floor as f32 / EXPOSURE_END_FRAME as f32)
                    + offset;
                let b = right.data[pixel][channel]
                    * 2.0_f32.powf((floor + 1) as f32 / EXPOSURE_END_FRAME as f32)
                    + offset;
                let expected = a + blend * (b - a);
                let actual = channels[channel][pixel];
                saw_negative |= expected < 0.0 && actual < 0.0;
                saw_hdr |= expected > 1.0 && actual > 1.0;
                assert!((actual - expected).abs() < 2e-5,
                    "file={index}, source={mapped}, pixel={pixel}, channel={channel}: actual={actual}, expected={expected}");
            }
            assert_eq!(alpha, 1.0);
        }
        witnesses.push([channels[0][0], channels[1][0], channels[2][0]]);
    }
    assert!(
        saw_negative && saw_hdr,
        "actual encoded files must witness negative and HDR values: negative={saw_negative}, hdr={saw_hdr}, source_space={:?}, source_pixels={:?}",
        sources[0].rgba_f32().color_space,
        sources.iter().map(|source| source.rgba_f32().data[0]).collect::<Vec<_>>()
    );
    assert!(
        witnesses.windows(2).all(|pair| pair[0] != pair[1]),
        "ordered files distinguish mapped source times"
    );
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
        edited_author
    );
    let diagnostics = state.export_queue_diagnostics();
    assert!(diagnostics.worker_failure.is_none());
    assert_eq!(
        diagnostics.pending + diagnostics.running + diagnostics.cancelling + diagnostics.committing,
        0
    );
    assert_eq!(diagnostics.failures, 0);
    assert!(state.undo_timeline().unwrap());
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap().find_clip(clip).unwrap()).unwrap(),
        authored_clip
    );
    state.close_project().unwrap();
}
