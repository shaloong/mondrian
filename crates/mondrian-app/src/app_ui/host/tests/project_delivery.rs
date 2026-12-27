//! Exercise the document, plugin, modal, queue and media-import adapters on a retained
//! five-minute Golden run. Supply isolated system paths instead of opening native file pickers.

use super::*;
use crate::app::product_action::AudioProcessorInsertClapPayload;
use crate::app::ui_actions as actions;
use crate::app_ui::project_prompt;
use mondrian_export::{
    preset::{BuiltinExportPreset, TimelineExportRange},
    queue::JobStatus,
};
use mondrian_media::info::{AudioCodec, ChannelLayout, PixelFormat, VideoCodec, VideoCodecProfile};
use mondrian_timeline::{
    AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
    AudioProcessorRackPlacement,
};

fn viewport() -> Rect {
    Rect::new(0.0, 0.0, 1064.0, 640.0)
}

fn route(host: &mut AppUiHost, action: Action, files: &ProjectDialogPlatform) {
    let pending = PendingUiActions::default();
    pending.push(action);
    host.drain_pending_actions(&pending, viewport(), files);
}

fn wait_until(host: &mut AppUiHost, seconds: u64, ready: impl Fn(&AppState) -> bool) {
    let start = Instant::now();
    while !ready(&host.app_state()) {
        host.poll_background_tasks(viewport());
        assert!(
            start.elapsed() < Duration::from_secs(seconds),
            "workbench timeout: {:?}, {:?}",
            host.app_state().status_hint(),
            host.app_state().export_jobs_snapshot()
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn open(host: &mut AppUiHost, project: &Path) {
    let files = ProjectDialogPlatform {
        open_paths: Some(vec![project.to_owned()]),
        save_path: None,
    };
    route(
        host,
        actions::app_shell_open_project_dialog_action(),
        &files,
    );
    wait_until(host, 90, |state| !state.has_pending_project_open());
    assert_eq!(
        host.mode(),
        AppUiMode::Workspace,
        "{:?}",
        host.app_state().status_hint()
    );
    TreeWalker::layout(host.active_root_mut(), viewport());
    assert!(host.viewer_presentation_geometry(1.0).is_some());
}

fn state_with_worker() -> AppState {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("built audio worker"));
    AppState::with_clap_catalog(Arc::new(
        mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper).expect("CLAP catalog"),
    ))
}

fn insert_eq(
    host: &mut AppUiHost,
    files: &ProjectDialogPlatform,
) -> mondrian_core::AudioProcessorInstanceId {
    let path = PathBuf::from(std::env::var_os("MONDRIAN_DUSK_EQ_CLAP").expect("4K EQ 2"));
    route(
        host,
        ProductAction::Audio(AudioProductAction::InstallClapLibrary(
            AudioInstallClapLibraryPayload { path },
        ))
        .into_external_action(),
        files,
    );
    let catalog = host.app_state().installed_clap_processors().expect("installed EQ");
    let [eq] = catalog.as_slice() else {
        panic!("EQ discovery: {:?}", host.app_state().status_hint())
    };
    assert!(eq.name.contains("4K EQ") && eq.version.as_deref() == Some("1.0.6"));
    let output_id = host.app_state().active_sequence().expect("hero").audio_program.outputs[0].id;
    route(
        host,
        ProductAction::Audio(AudioProductAction::InsertClapProcessor(
            AudioProcessorInsertClapPayload {
                address: AudioProcessorRackAddress::ChannelStrip {
                    owner: AudioChannelStripOwner::ProgramOutput { output_id },
                    rack: AudioChannelStripRack::PreFader,
                },
                plugin_id: eq.plugin_id.clone(),
                audio_port_configuration: None,
                placement: AudioProcessorRackPlacement::End,
            },
        ))
        .into_external_action(),
        files,
    );
    let state = host.app_state();
    let output = &state.active_sequence().expect("hero").audio_program.outputs[0];
    output
        .strip
        .pre_fader
        .processors
        .last()
        .unwrap_or_else(|| panic!("insert EQ: {:?}", state.status_hint()))
        .id
}

// The canonical project has five minutes of sound but stops supplying picture at 21s.
// Exercise import and exact V1 edits in the review copy, leaving all Golden evidence intact.
fn extend_picture(host: &mut AppUiHost) {
    let path = PathBuf::from(
        std::env::var_os("MONDRIAN_WORKBENCH_VIDEO").expect("five-minute Main10 source"),
    );
    let files = ProjectDialogPlatform {
        open_paths: Some(vec![path.clone()]),
        save_path: None,
    };
    route(
        host,
        actions::app_shell_import_media_dialog_action(),
        &files,
    );
    wait_until(host, 90, |state| state.pending_media_import_batches() == 0);
    let canonical = path.canonicalize().expect("Main10 path");
    let (asset_id, target_track_id, time_base) = {
        let state = host.app_state();
        let assets = state.asset_library().unwrap().list_assets().unwrap();
        let asset = assets
            .iter()
            .find(|asset| {
                asset
                    .file_path()
                    .is_some_and(|p| p.canonicalize().ok().as_ref() == Some(&canonical))
            })
            .expect("imported picture");
        assert_eq!(
            asset.media_probe().unwrap().primary_video().unwrap().codec_profile,
            VideoCodecProfile::HevcMain10
        );
        let sequence = state.active_sequence().unwrap();
        (asset.id, sequence.video_tracks[0].id, sequence.time_base())
    };
    for (start, end) in [(100, 150), (525, 7_500)] {
        let position = FramePosition::new(start, time_base);
        route(
            host,
            actions::timeline_drop_asset_action(actions::TimelineDropAssetPayload {
                asset_id,
                target_track_id,
                position,
            }),
            &files,
        );
        let start_time = TimelineTime::from_frame_position(position).unwrap();
        let id = {
            let state = host.app_state();
            state.active_sequence().unwrap().video_tracks[0]
                .clips
                .iter()
                .find(|clip| clip.position == start_time)
                .unwrap_or_else(|| panic!("missing V1 edit at {start}: {:?}", state.status_hint()))
                .id
        };
        let position = FramePosition::new(end, time_base);
        route(
            host,
            actions::timeline_trim_clips_action(actions::TimelineTrimClipsPayload {
                clip_ids: vec![id],
                edge: actions::TimelineTrimPayloadEdge::Out,
                position,
            }),
            &files,
        );
        let state = host.app_state();
        let clip = state.active_sequence().unwrap().video_tracks[0]
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .unwrap();
        assert_eq!(
            clip.end_position().unwrap(),
            TimelineTime::from_frame_position(position).unwrap(),
            "V1 trim: {:?}",
            state.status_hint()
        );
    }
}

fn assert_picture_coverage(state: &AppState) {
    let sequence = state.active_sequence().unwrap();
    let mut coverage = vec![false; 7_500];
    for clip in sequence.video_tracks.iter().flat_map(|track| &track.clips) {
        let frame = |time: TimelineTime| {
            usize::try_from(
                time.to_frame_position(
                    sequence.settings.frame_rate,
                    mondrian_core::FrameRounding::Nearest,
                )
                .unwrap()
                .frame,
            )
            .unwrap()
        };
        coverage[frame(clip.position)..frame(clip.end_position().unwrap())].fill(true);
    }
    assert!(
        coverage.iter().all(|covered| *covered),
        "gap at {:?}",
        coverage.iter().position(|covered| !covered)
    );
}

fn run_delivery(range: TimelineExportRange, seconds: f64) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let source = PathBuf::from(
        std::env::var_os("MONDRIAN_WORKBENCH_GOLDEN_PROJECT").expect("retained Golden project"),
    );
    let output = PathBuf::from(
        std::env::var_os("MONDRIAN_WORKBENCH_RUN").expect("fresh absolute output directory"),
    );
    assert!(source.is_absolute() && output.is_absolute());
    std::fs::create_dir(&output).expect("fresh output directory");
    let project = output.join("Review.mdp");
    let mut host = AppUiHost::new_with_preferences_path(
        state_with_worker(),
        AppUiPreferences::default(),
        output.join("preferences.json"),
    );
    open(&mut host, &source);
    let hero = host.app_state().active_sequence_id().expect("hero");
    let child = host
        .app_state()
        .sequences()
        .iter()
        .find(|sequence| sequence.id != hero)
        .expect("nested child")
        .id;
    let files = ProjectDialogPlatform { open_paths: None, save_path: Some(project.clone()) };
    route(
        &mut host,
        actions::timeline_open_nested_sequence_action(actions::SequenceTargetPayload {
            sequence_id: child,
        }),
        &files,
    );
    assert_eq!(host.app_state().active_sequence_id(), Some(child));
    route(
        &mut host,
        actions::sequence_return_to_parent_action(),
        &files,
    );
    assert_eq!(host.app_state().active_sequence_id(), Some(hero));
    route(
        &mut host,
        project_prompt::action(project_prompt::DUPLICATE),
        &files,
    );
    let fork = host.app_state().active_sequence_id().expect("copy");
    assert_ne!(fork, hero);
    route(
        &mut host,
        project_prompt::action(project_prompt::DELETE),
        &files,
    );
    assert!(host.app_state().sequence_by_id(fork).is_some());
    route(
        &mut host,
        project_prompt::action(project_prompt::CONFIRM),
        &files,
    );
    assert!(host.app_state().sequence_by_id(fork).is_none());
    route(
        &mut host,
        actions::sequence_switch_active_action(actions::SequenceTargetPayload {
            sequence_id: hero,
        }),
        &files,
    );
    route(
        &mut host,
        actions::app_shell_project_settings_action(),
        &files,
    );
    route(
        &mut host,
        actions::app_shell_project_settings_draft_changed_action(
            actions::ProjectSettingsDraftUpdatePayload::ProxyEnabled(false),
        ),
        &files,
    );
    route(
        &mut host,
        actions::app_shell_confirm_project_settings_action(),
        &files,
    );
    assert!(!host.app_state().project_settings().proxy_enabled);
    extend_picture(&mut host);
    let eq = insert_eq(&mut host, &files);
    route(
        &mut host,
        actions::app_shell_save_project_as_dialog_action(),
        &files,
    );
    wait_until(&mut host, 90, |state| {
        state.current_project_path() == Some(project.as_path())
    });
    assert!(!host.app_state().has_unsaved_project_changes());
    route(&mut host, Action::CloseProject, &files);
    wait_until(&mut host, 90, |state| !state.has_open_project());
    drop(host);
    let preferences_path = output.join("preferences.json");
    let preferences = load_app_ui_preferences_from(&preferences_path);
    assert_eq!(preferences.installed_audio_plugins.len(), 1);
    let mut host =
        AppUiHost::new_with_preferences_path(state_with_worker(), preferences, preferences_path);
    wait_until(&mut host, 30, |state| {
        state.installed_clap_processors().expect("restored catalog").len() == 1
    });
    open(&mut host, &project);
    assert_eq!(
        host.app_state().active_sequence().expect("hero").audio_program.outputs[0]
            .strip
            .pre_fader
            .processors
            .last()
            .expect("reopened EQ")
            .id,
        eq
    );
    assert_eq!(host.app_state().active_sequence_id(), Some(hero));
    assert!(!host.app_state().can_delete_sequence(child));
    assert!(!host.app_state().project_settings().proxy_enabled);
    assert_picture_coverage(&host.app_state());
    let workspace = host.root().workspace_preset();
    let mut rendered = Vec::new();
    for (preset, name) in [
        (BuiltinExportPreset::H264AacSdr1080p, "Review.mp4"),
        (BuiltinExportPreset::HevcMain10Aac, "Master.mp4"),
    ] {
        let path = output.join(name);
        let previous = host.app_state().export_jobs_snapshot().len();
        route(
            &mut host,
            crate::app_ui::panels::DetailPage::Overview.action(),
            &files,
        );
        for edit in [
            actions::ExportDraftEdit::BuiltinPreset(preset),
            actions::ExportDraftEdit::Range(range),
            actions::ExportDraftEdit::OutputPath(path.to_string_lossy().into_owned()),
        ] {
            route(&mut host, actions::export_edit_draft_action(edit), &files);
        }
        route(&mut host, actions::export_enqueue_draft_action(), &files);
        assert_eq!(
            host.app_state().export_jobs_snapshot().len(),
            previous + 1,
            "admission: {:?}",
            host.app_state().status_hint()
        );
        route(&mut host, actions::app_shell_close_modal_action(), &files);
        assert_eq!(host.root().workspace_preset(), workspace);
        wait_until(&mut host, 14_400, |state| {
            state.export_jobs_snapshot().iter().all(|job| job.status.is_terminal())
        });
        for job in host.app_state().export_jobs_snapshot() {
            assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
        }
        assert!(path.is_file());
        rendered.push(path);
    }

    let import = ProjectDialogPlatform {
        open_paths: Some(rendered.clone()),
        save_path: None,
    };
    route(
        &mut host,
        actions::app_shell_import_media_dialog_action(),
        &import,
    );
    wait_until(&mut host, 90, |state| {
        state.pending_media_import_batches() == 0
    });
    let assets = host.app_state().asset_library().unwrap().list_assets().unwrap();
    for (index, path) in rendered.into_iter().enumerate() {
        let canonical = path.canonicalize().unwrap();
        let media = assets
            .iter()
            .find(|asset| {
                asset
                    .file_path()
                    .is_some_and(|p| p.canonicalize().ok().as_ref() == Some(&canonical))
            })
            .expect("reimported output")
            .media_probe()
            .expect("probe");
        let video = media.primary_video().expect("video");
        let audio = media.primary_audio().expect("audio");
        let (codec, profile, pixels, dimensions) = if index == 0 {
            (
                VideoCodec::H264,
                VideoCodecProfile::H264High,
                PixelFormat::Yuv420p,
                (1920, 1080),
            )
        } else {
            (
                VideoCodec::H265,
                VideoCodecProfile::HevcMain10,
                PixelFormat::Yuv420p10le,
                (3840, 2160),
            )
        };
        assert_eq!((video.width, video.height), dimensions);
        assert_eq!(video.codec, codec);
        assert_eq!(video.codec_profile, profile);
        assert_eq!(video.pixel_format, pixels);
        assert!(video.pixel_format_proven && video.frame_rate_proven);
        assert_eq!(audio.codec, AudioCodec::Aac);
        assert_eq!(audio.channel_layout, ChannelLayout::Stereo);
        assert_eq!(audio.channels, 2);
        assert_eq!(audio.sample_rate, 48_000);
        assert!((media.duration.as_secs_f64() - seconds).abs() < 0.1);
        eprintln!(
            "reimport {} {}x{} {:?} {:?} {:?} {}Hz {:?}",
            path.display(),
            video.width,
            video.height,
            video.codec,
            video.color_interpretation,
            media.duration,
            audio.sample_rate,
            audio.channel_layout
        );
    }
    host.app_state.borrow_mut().close_project().expect("close isolated copy");
}

#[test]
#[ignore = "requires retained Golden media, the audio worker, 4K EQ 2 and both encoders"]
fn workbench_golden_range_roundtrip() {
    run_delivery(
        TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 25 },
        1.0,
    );
}

#[test]
#[ignore = "requires retained Golden media, the audio worker, 4K EQ 2 and two full-length exports"]
fn workbench_golden_full_roundtrip() {
    run_delivery(TimelineExportRange::EntireSequence, 300.0);
}
