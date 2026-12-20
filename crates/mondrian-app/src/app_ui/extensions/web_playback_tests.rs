//! Paired playback measurements on the real editor clock, CPU Preview path
//! and GPU UI compositor. No native swapchain, decoder or device audio claim.
use super::*;
use mondrian_core::{
    types::{AssetId, Color},
    FramePosition, Rational, TimelineTime,
};
use mondrian_timeline::{Clip, Sequence, SequenceSettings};
use mondrian_ui_core::TreeWalker;

const SIZE: (u32, u32) = (1280, 720);
const BOUNDS: Rect = Rect {
    x: 0.,
    y: 0.,
    width: SIZE.0 as f32,
    height: SIZE.1 as f32,
};
const FPS: i64 = 24;
const NATIVE: &str = include_str!("../../../../../docs/extensions/examples/shot-panel.json");

fn sequence() -> AppState {
    let settings = SequenceSettings {
        frame_rate: Rational::new(FPS, 1),
        ..SequenceSettings::default().with_resolution(320, 180)
    };
    let mut seq = Sequence::with_settings("Web panel playback", settings).unwrap();
    let base = seq.time_base();
    let time = |n| TimelineTime::from_frame_position(FramePosition::new(n, base)).unwrap();
    // Make a frozen Viewer or an empty sequence detectable. Each cut
    // reverses the dominant channel at the centre of the real Viewer raster.
    for i in 0..12 {
        let color = if i % 2 == 0 {
            [200, 30, 30]
        } else {
            [30, 30, 200]
        };
        let clip = Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(color[0], color[1], color[2], 255),
            time(i * FPS / 2),
            time(FPS / 2),
        )
        .unwrap();
        seq.video_tracks[0].add_clip(clip).unwrap();
    }
    let mut state = AppState::new();
    state.test_set_sequence(Some(seq));
    // Installing a fixture changes the document only. Have Playback issue
    // the initial still demand before the Window asks Preview for pixels.
    state.seek(0).unwrap();
    state
}

fn dispatch(host: &mut AppUiHost, action: Action) {
    let pending = PendingUiActions::default();
    pending.push(action);
    host.drain_pending_actions(&pending, BOUNDS, &NoopPlatformService);
}

// As in the Window, reading the Viewer model is not a request for work.
// Even a CPU fallback raster is scheduled via the current/successor path.
fn prepare_viewer(host: &AppUiHost) {
    use crate::{app::preview_execution::PreviewGpuFrameState, app_ui::host::ViewerGpuPreparation};
    let Some(preparation) = host.viewer_gpu_preparation(Instant::now()) else {
        return;
    };
    let candidate = match preparation {
        ViewerGpuPreparation::Current => host.gpu_preview_frame_for_current_state(),
        ViewerGpuPreparation::Successor => host.gpu_preview_successor_for_current_state(),
    };
    match candidate {
        PreviewGpuFrameState::Loading => {}
        PreviewGpuFrameState::PreparedRaster(intent) => {
            assert_eq!(preparation, ViewerGpuPreparation::Successor);
            host.observe_prepared_raster_preroll(intent);
        }
        PreviewGpuFrameState::Unavailable(reason) => panic!("Viewer unavailable: {reason:?}"),
        _ => panic!("unexpected presentation carrier for CPU playback"),
    }
}

fn draw(host: &AppUiHost, panels: &Panels) -> Vec<DrawCommand> {
    let mut encoder = DrawEncoder::new();
    let theme = mondrian_ui_theme::current_theme();
    TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, BOUNDS, 1.);
    let commands = encoder.finish();
    for panel in panels.frames() {
        assert!(commands
            .iter()
            .any(|c| matches!(c,DrawCommand::ExternalTexture{key,..} if key.as_str()==panel.key)));
    }
    commands
}

fn viewer(commands: &[DrawCommand]) -> Option<(Rect, bool)> {
    commands.iter().find_map(|c| {
        let DrawCommand::RasterImage { width, height, rgba, bounds, .. } = c else {
            return None;
        };
        if *width < 80 || *width * 9 != *height * 16 {
            return None;
        }
        let offset = ((*height / 2) * *width + *width / 2) as usize * 4;
        let (r, b) = (rgba[offset], rgba[offset + 2]);
        (r.abs_diff(b) > 64).then_some((*bounds, r > b))
    })
}

fn play(path: &Path, count: usize, gpu: &mut TestUiFramebuffer) -> Rect {
    let mut host = AppUiHost::new_with_preferences_path(
        sequence(),
        AppUiPreferences::default(),
        path.to_owned(),
    );
    let mut panels = Panels::new(4096);
    TreeWalker::layout(host.active_root_mut(), BOUNDS);
    host.request_viewer_cpu_fallback("measure panel cost with a fixed CPU Preview and GPU UI");
    host.refresh_if_dirty(BOUNDS);
    // Replace the same native dock tab in each run, then add a floating
    // window. Never gain time by shrinking or hiding the Viewer.
    let owner = if count == 0 {
        "studio.shots"
    } else {
        "studio.web-shots"
    };
    dispatch(
        &mut host,
        Action::FocusPanel(PanelKind::Extension(super::super::super::dock::panel_id(
            owner, "shots",
        ))),
    );
    if count == 2 {
        let action = float_menu_action(&host, "studio.web-shots#alternate");
        dispatch(&mut host, action);
    }
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), count);
    let expected: usize = panels.frames().map(|f| f.pixels.len()).sum();
    assert_eq!(gpu.web_upload_bytes(&panels), expected);
    let deadline = Instant::now() + Duration::from_secs(15);
    let canvas = loop {
        prepare_viewer(&host);
        host.poll_background_tasks(BOUNDS);
        host.refresh_if_dirty(BOUNDS);
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        let commands = draw(&host, &panels);
        if let Some((rect, true)) = viewer(&commands) {
            gpu.render(commands);
            break rect;
        }
        if Instant::now() >= deadline {
            let rasters = commands
                .iter()
                .filter_map(|c| match c {
                    DrawCommand::RasterImage { width, height, rgba, .. } if *width >= 80 => {
                        let i = ((*height / 2) * *width + *width / 2) as usize * 4;
                        Some((width, height, &rgba[i..i + 4]))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            panic!(
                "initial raster missing for {count} panels, feedback={:?}, rasters={rasters:?}",
                host.root().viewer_playback_feedback()
            );
        }
        std::thread::sleep(Duration::from_millis(3));
    };
    dispatch(&mut host, Action::TogglePlay);
    let started = Instant::now();
    let mut poll_time = Duration::ZERO;
    let mut turns = 0u32;
    let mut draws = Vec::new();
    let mut changes = 0;
    let mut previous = true;
    let mut uploaded = 0;
    while host.app_state().current_frame() < FPS * 2 {
        assert!(
            host.is_playback_active() && started.elapsed() < Duration::from_secs(15),
            "transport stalled with {count} panels: {:?}, feedback={:?}, deliveries={:?}, demand={:?}, draws={}",
            host.app_state().playback_diagnostic_snapshot(),host.root().viewer_playback_feedback(),host.app_state().playback_evidence_report().deliveries,host.app_state().pending_playback_frame_demand_identity(),draws.len()
        );
        let tick = Instant::now();
        let changed = host.advance_playback_clock(tick, BOUNDS);
        let background = host.poll_background_tasks(BOUNDS);
        prepare_viewer(&host);
        let before = Instant::now();
        let result = host.root_mut().poll_web_panels(&mut panels, 1.);
        poll_time += before.elapsed();
        turns += 1;
        assert!(result.actions.is_empty());
        assert_eq!(panels.frames().count(), count);
        if changed || background.repaint_required || result.repaint || host.has_pending_ui_refresh()
        {
            host.refresh_if_dirty(BOUNDS);
            uploaded += gpu.web_upload_bytes(&panels);
            let commands = draw(&host, &panels);
            if let Some((rect, red)) = viewer(&commands) {
                assert_eq!(rect, canvas);
                changes += usize::from(red != previous);
                previous = red;
            }
            gpu.submit(commands);
            draws.push(tick.elapsed());
        }
        if !background.needs_follow_up_poll {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let elapsed = started.elapsed();
    let deliveries = host.app_state().playback_evidence_report().deliveries;
    assert!(
        changes >= 2,
        "no repeated cuts with {count} panels, ready={} late={}",
        deliveries.ready,
        deliveries.late
    );
    assert_eq!(uploaded, 0, "static browser frames were uploaded again");
    draws.sort_unstable();
    eprintln!("panel-playback count={count} elapsed={elapsed:?} draws={} cuts={changes} ready={} late={} failed={} poll={:?} submit50={:?} submit95={:?} initial={expected} reupload={uploaded}",draws.len(),deliveries.ready,deliveries.late,deliveries.failed,poll_time/turns,draws[draws.len()/2],draws[(draws.len()*95).div_ceil(100)-1]);
    dispatch(&mut host, Action::TogglePlay);
    assert!(!host.is_playback_active());
    assert!(panels.shutdown());
    assert_eq!(gpu.sync_web_panels(&panels), 0);
    canvas
}

#[test]
#[ignore = "requires real browser workers and GPU UI rendering"]
fn web_panel_playback_keeps_the_viewer_live_without_static_reuploads() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    let mut second = package["windows"][0].clone();
    second["id"] = json!("alternate");
    package["windows"].as_array_mut().unwrap().push(second);
    install(&path, &package.to_string(), FLAGS).unwrap();
    install(&path, NATIVE, &["--allow-edit"]).unwrap();
    activate(snapshot(&path));
    let mut gpu = TestUiFramebuffer::new(SIZE);
    let mut reference = None;
    for (run, count) in [0, 1, 2, 2, 1, 0].into_iter().enumerate() {
        let canvas = play(&dir.path().join(format!("prefs-{run}")), count, &mut gpu);
        assert_eq!(*reference.get_or_insert(canvas), canvas);
    }
    ACTIVE.with(|slot| slot.take());
}
