//! Paired playback measurements on the real editor clock, CPU Preview path
//! and GPU UI compositor. No native swapchain or device audio claim.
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

fn cuts() -> AppState {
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

// Keep the input outside the project and the library inside the test. Import
// a fresh binding per run so playback never borrows another run's warm frames.
fn footage(source: &Path, library_root: &Path) -> (AppState, i64) {
    use crate::app::product_action::TimelineDropAssetPayload;
    use mondrian_assets::{AssetLibrary, AssetMediaProbeCandidate};
    use mondrian_core::FrameRounding;
    use mondrian_media::{probe_media_info, MediaFileFingerprint};

    let library = AssetLibrary::open(library_root.to_owned()).unwrap();
    let fingerprint = MediaFileFingerprint::capture(source);
    let info = probe_media_info(source).unwrap();
    let video = info.primary_video().expect("expected a video stream");
    assert!(video.frame_rate_proven);
    let settings = SequenceSettings {
        frame_rate: video.frame_rate,
        ..SequenceSettings::default().with_resolution(video.width, video.height)
    };
    let duration = TimelineTime::new(30, 1).unwrap();
    assert!(
        video.exact_duration.is_some_and(|end| end > duration),
        "need more than 30 seconds of moving footage"
    );
    let end = duration
        .to_frame_position(video.frame_rate, FrameRounding::Nearest)
        .unwrap()
        .frame;
    assert!(end > 0);
    let probe = AssetMediaProbeCandidate::new(source.to_owned(), fingerprint, info).unwrap();
    let asset_id = library.commit_media_probe(probe, None).unwrap();
    let seq = Sequence::with_settings("Web panel footage", settings).unwrap();
    let placement = TimelineDropAssetPayload {
        asset_id,
        target_track_id: seq.video_tracks[0].id,
        position: FramePosition::new(0, seq.time_base()),
    };
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    state.test_set_sequence(Some(seq));
    state.place_asset_on_timeline(placement).unwrap();
    state.clear_selection();
    state.seek(0).unwrap();
    (state, end)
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
    // Mirror Window's cost-based lookahead before the immediate request.
    // With CPU fallback there are no staged GPU candidates or submissions
    // to retire. Offsets zero and one already have owners below.
    if let Some(offset) = host.preferred_cpu_lookahead().filter(|&n| n > 1) {
        match host.gpu_preview_lookahead_for_current_state(offset) {
            PreviewGpuFrameState::Loading
            | PreviewGpuFrameState::Prepared
            | PreviewGpuFrameState::PreparedRaster(_) => {}
            PreviewGpuFrameState::Unavailable(reason) => {
                panic!("lookahead unavailable: {reason:?}")
            }
            _ => panic!("unexpected lookahead carrier for CPU playback"),
        }
    }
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

#[derive(PartialEq, Eq)]
enum Sample {
    Cut(bool),
    Motion([[u8; 3]; 25]),
}

fn viewer(host: &AppUiHost, commands: &[DrawCommand], media: bool) -> Option<(Rect, Sample)> {
    // Media clips add Timeline thumbnails. Only compare the Viewer raster.
    let canvas = host.viewer_presentation_geometry(1.)?.canvas_rect;
    commands.iter().find_map(|c| {
        let DrawCommand::RasterImage { width, height, rgba, bounds, .. } = c else {
            return None;
        };
        if *bounds != canvas || *width == 0 || *height == 0 {
            return None;
        }
        let (width, height) = (*width, *height);
        let pixel = |x: u32, y: u32| {
            let offset = (y * width + x) as usize * 4;
            [rgba[offset], rgba[offset + 1], rgba[offset + 2]]
        };
        if media {
            // Sample the interior without a synchronous GPU readback or a full frame copy.
            let grid = std::array::from_fn(|i| {
                pixel(
                    (i as u32 % 5 + 1) * width / 6,
                    (i as u32 / 5 + 1) * height / 6,
                )
            });
            return Some((canvas, Sample::Motion(grid)));
        }
        let [r, _, b] = pixel(width / 2, height / 2);
        (r.abs_diff(b) > 64).then_some((canvas, Sample::Cut(r > b)))
    })
}

fn prime(
    host: &mut AppUiHost,
    panels: &mut Panels,
    gpu: &mut TestUiFramebuffer,
    count: usize,
    media: bool,
) -> (Rect, Sample) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        prepare_viewer(host);
        host.poll_background_tasks(BOUNDS);
        host.refresh_if_dirty(BOUNDS);
        assert!(wait(host, panels, 1.).is_empty());
        let commands = draw(host, panels);
        if let Some((rect, sample)) = viewer(host, &commands, media)
            && sample != Sample::Cut(false)
        {
            gpu.render(commands);
            return (rect, sample);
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
    }
}

#[derive(Clone, Copy, Debug)]
enum Workload {
    Shots(usize),
    DynamicShots(usize),
    Opacity { drag: bool },
}

struct Drag {
    router: EventRouter,
    bounds: Rect,
    next: Instant,
    inputs: usize,
}

impl Drag {
    fn begin(host: &mut AppUiHost, panel: PanelKind) -> Self {
        let slider = mounted(host.root(), panel).unwrap().child(0).unwrap();
        assert_eq!(
            slider.accessibility().unwrap().role,
            AccessibilityRole::Slider
        );
        let mut drag = Self {
            router: EventRouter::new(host.active_root().id()),
            bounds: slider.accessibility_bounds().unwrap(),
            next: Instant::now(),
            inputs: 0,
        };
        drag.send(
            host,
            UiEvent::MouseDown {
                position: drag.bounds.center(),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        );
        drag
    }

    fn send(&mut self, host: &mut AppUiHost, event: UiEvent) {
        assert_eq!(
            self.router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("drag dispatched a command")
            ),
            EventResult::Handled
        );
    }

    fn advance(&mut self, host: &mut AppUiHost, now: Instant, start: Instant) {
        assert!(host.has_transient_interaction() && self.router.captured().is_some());
        if now < self.next {
            return;
        }
        // Coalesce missed pointer samples. Never block playback on a bitmap.
        self.next = now + Duration::from_secs_f64(1. / 60.);
        let phase = now.duration_since(start).as_secs_f32() % 2.;
        let x = self.bounds.x + self.bounds.width * (0.05 + 0.9 * (phase - 1.).abs());
        self.send(
            host,
            UiEvent::MouseMove {
                position: Point::new(x, self.bounds.center().y),
                modifiers: Modifiers::none(),
            },
        );
        self.inputs += 1;
    }

    fn release(mut self, host: &mut AppUiHost, panels: &mut Panels, minimum: bool) {
        let offset = if minimum { 1. } else { self.bounds.width - 1. };
        let position = Point::new(self.bounds.x + offset, self.bounds.center().y);
        let modifiers = Modifiers::none();
        self.send(host, UiEvent::MouseMove { position, modifiers });
        self.send(
            host,
            UiEvent::MouseUp { position, modifiers, button: MouseButton::Left },
        );
        assert!(self.router.captured().is_none() && !host.has_transient_interaction());
        assert!(wait(host, panels, 1.).is_empty());
    }
}

fn play(
    path: &Path,
    workload: Workload,
    gpu: &mut TestUiFramebuffer,
    source: Option<&Path>,
) -> Rect {
    let (mut state, end) = match source {
        Some(media) => footage(media, &path.with_extension("library")),
        None => (cuts(), FPS * 2),
    };
    let (count, owner, window) = match workload {
        Workload::Shots(0) | Workload::DynamicShots(0) => (0, "studio.shots", "shots"),
        Workload::Shots(n) | Workload::DynamicShots(n) => (n, "studio.web-shots", "shots"),
        Workload::Opacity { .. } => {
            let id = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
            state.select_clip_by_id(id).unwrap();
            (1, "studio.web-opacity", "mix")
        }
    };
    let panel = PanelKind::Extension(super::super::super::dock::panel_id(owner, window));
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), path.to_owned());
    let mut panels = Panels::new(4096);
    TreeWalker::layout(host.active_root_mut(), BOUNDS);
    host.request_viewer_cpu_fallback("measure panel cost with a fixed CPU Preview and GPU UI");
    host.refresh_if_dirty(BOUNDS);
    // Replace the same native dock tab in each run, then add a floating
    // window. Never gain time by shrinking or hiding the Viewer.
    dispatch(&mut host, Action::FocusPanel(panel));
    if count == 2 {
        let action = float_menu_action(&host, "studio.web-shots#alternate");
        dispatch(&mut host, action);
    }
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), count);
    let expected: usize = panels.frames().map(|f| f.pixels.len()).sum();
    assert_eq!(gpu.web_upload_bytes(&panels), expected);
    let (canvas, mut previous) = prime(&mut host, &mut panels, gpu, count, source.is_some());
    dispatch(&mut host, Action::TogglePlay);
    let revision = host.app_state().project_author_generation();
    let opacity = |host: &AppUiHost| {
        host.app_state().active_sequence().unwrap().video_tracks[0].clips[0]
            .transform
            .evaluate_opacity(TimelineTime::ZERO)
    };
    let original = opacity(&host);
    let mut drag =
        matches!(workload, Workload::Opacity { drag: true }).then(|| Drag::begin(&mut host, panel));
    let mut updates = [0usize; 3];
    let started = Instant::now();
    let mut poll_time = Duration::ZERO;
    let mut turns = 0u32;
    let mut draws = Vec::new();
    let mut changes = 0;
    let mut intervals = [0usize; 3];
    let timeout = if source.is_some() {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(15)
    };
    let mut uploaded = 0;
    while host.app_state().current_frame() < end {
        assert!(
            host.is_playback_active() && started.elapsed() < timeout,
            "transport stalled with {count} panels: {:?}, feedback={:?}, deliveries={:?}, demand={:?}, draws={}",
            host.app_state().playback_diagnostic_snapshot(),host.root().viewer_playback_feedback(),host.app_state().playback_evidence_report().deliveries,host.app_state().pending_playback_frame_demand_identity(),draws.len()
        );
        let tick = Instant::now();
        if let Some(drag) = &mut drag {
            drag.advance(&mut host, tick, started);
        }
        let changed = host.advance_playback_clock(tick, BOUNDS);
        let background = host.poll_background_tasks(BOUNDS);
        prepare_viewer(&host);
        let before = Instant::now();
        let result = host.root_mut().poll_web_panels(&mut panels, 1.);
        poll_time += before.elapsed();
        turns += 1;
        assert!(result.actions.is_empty());
        assert_eq!(panels.frames().count(), count);
        if changed || background.repaint_required || result.repaint || host.needs_ui_redraw() {
            host.refresh_if_dirty(BOUNDS);
            let bytes = gpu.web_upload_bytes(&panels);
            let interval = (3 * host.app_state().current_frame() / end).clamp(0, 2) as usize;
            if bytes > 0 {
                updates[interval] += 1;
                uploaded += bytes;
            }
            let commands = draw(&host, &panels);
            if let Some((rect, frame)) = viewer(&host, &commands, source.is_some()) {
                assert_eq!(rect, canvas);
                if frame != previous {
                    changes += 1;
                    intervals[interval] += 1;
                    previous = frame;
                }
            }
            gpu.submit(commands);
            draws.push(tick.elapsed());
        }
        if !background.needs_follow_up_poll {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let elapsed = started.elapsed();
    let evidence = host.app_state().playback_evidence_report();
    let deliveries = evidence.deliveries;
    if source.is_some() {
        assert_eq!(
            deliveries.failed, 0,
            "failed delivery during media playback"
        );
        assert!(
            intervals.iter().all(|&n| n >= 2),
            "frozen Viewer with {count} panels: {intervals:?}, draws={}, demands={}, superseded={}, deliveries={deliveries:?}, clock={:?}, scale={:?}, feedback={:?}, lead={:?}",
            draws.len(),
            evidence.demand_count,
            evidence.superseded_demand_count,
            evidence.clock_residency,
            evidence.preview_scale_reductions,
            host.root().viewer_playback_feedback(),
            host.preferred_cpu_lookahead(),
        );
    }
    assert!(
        changes >= 2,
        "no repeated picture changes with {count} panels, ready={} late={}",
        deliveries.ready,
        deliveries.late
    );
    if let Some(drag) = &drag {
        assert!(
            updates.iter().all(|&n| n >= 2),
            "frozen slider: {updates:?} for {} inputs",
            drag.inputs
        );
    } else if matches!(workload, Workload::DynamicShots(n) if n > 0) {
        assert!(
            updates.iter().all(|&n| n > 0),
            "dynamic panel stopped updating: {updates:?}"
        );
        let naive = expected * updates.iter().sum::<usize>();
        assert!(
            uploaded > 0 && uploaded < naive,
            "small guest updates did not reuse texture rows"
        );
        assert_eq!(
            deliveries.failed, 0,
            "dynamic panel caused failed Viewer deliveries"
        );
    } else {
        assert_eq!(uploaded, 0, "static browser frames were uploaded again");
    }
    draws.sort_unstable();
    eprintln!("panel-playback count={count} workload={workload:?} updates={updates:?} inputs={} elapsed={elapsed:?} draws={} changes={changes} thirds={intervals:?} frames={end} ready={} late={} failed={} poll={:?} submit50={:?} submit95={:?} initial={expected} reupload={uploaded}",drag.as_ref().map_or(0, |d| d.inputs),draws.len(),deliveries.ready,deliveries.late,deliveries.failed,poll_time/turns,draws[draws.len()/2],draws[(draws.len()*95).div_ceil(100)-1]);
    assert_eq!(host.app_state().project_author_generation(), revision);
    let adjusting = drag.is_some();
    if let Some(drag) = drag {
        // A background model update can land while capture defers the
        // rebuild. Reproduce this independently of decoder scheduling.
        host.mark_dirty();
        host.refresh_if_dirty(BOUNDS);
        assert!(host.has_pending_ui_refresh());
        assert!(!host.needs_ui_redraw());
        drag.release(&mut host, &mut panels, original != 0.);
        assert!(host.needs_ui_redraw());
    }
    dispatch(&mut host, Action::TogglePlay);
    assert!(!host.is_playback_active());
    if adjusting {
        // A playhead refresh must preserve the final draft, never auto-apply it.
        host.refresh_if_dirty(BOUNDS);
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        let mut actions = activate_control(&mut host, panel, 1);
        assert_eq!(actions.len(), 1);
        let apply = actions.pop().unwrap();
        dispatch(&mut host, apply);
        let confirm = host.root().extension_preview_action().expect("review after playback");
        assert_eq!(host.app_state().project_author_generation(), revision);
        assert_eq!(opacity(&host), original);
        dispatch(&mut host, confirm);
        assert_eq!(opacity(&host), if original == 0. { 1. } else { 0. });
        dispatch(&mut host, Action::Undo);
        assert_eq!(opacity(&host), original);
    }
    assert!(panels.shutdown());
    assert_eq!(gpu.sync_web_panels(&panels), 0);
    canvas
}

#[test]
#[ignore = "requires real browser workers and GPU UI rendering"]
fn web_panel_playback_keeps_the_viewer_live_without_static_reuploads() {
    compare(None, false);
}

#[test]
#[ignore = "requires real browser workers and GPU UI rendering"]
fn web_panel_playback_keeps_dynamic_guest_updates_and_viewer_live() {
    compare(None, true);
}

fn footage_path() -> std::path::PathBuf {
    let source = std::env::var_os("MONDRIAN_PANEL_FOOTAGE").expect("set MONDRIAN_PANEL_FOOTAGE");
    Path::new(&source).canonicalize().unwrap()
}

#[test]
#[ignore = "set MONDRIAN_PANEL_FOOTAGE to moving video over 30 s, requires browser workers and GPU UI"]
fn web_panel_playback_decodes_media_without_static_reuploads() {
    compare(Some(&footage_path()), false);
}

#[test]
#[ignore = "set MONDRIAN_PANEL_FOOTAGE to moving video over 30 s, requires browser workers and GPU UI"]
fn web_panel_playback_decodes_media_with_dynamic_guests() {
    compare(Some(&footage_path()), true);
}

fn compare(source: Option<&Path>, dynamic: bool) {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    if dynamic {
        package["windows"][0]["web"]["script"] = json!(
            r#"
          const marker = document.createElement("div");
          marker.style.cssText = "position:fixed;right:0;bottom:0;width:16px;height:16px;background:red;pointer-events:none";
          document.body.append(marker);
          let alternate = false;
          let last = performance.now();
          window.addEventListener("mondrian-panel-frame", () => {
            const now = performance.now();
            if (now - last < 125) return;
            last = now;
            alternate = !alternate;
            marker.style.background = alternate ? "lime" : "red";
          });
        "#
        );
    }
    let mut second = package["windows"][0].clone();
    second["id"] = json!("alternate");
    package["windows"].as_array_mut().unwrap().push(second);
    let mut grants = FLAGS.to_vec();
    if dynamic {
        grants.push("--allow-compute");
    }
    install(&path, &package.to_string(), &grants).unwrap();
    install(&path, NATIVE, &["--allow-edit"]).unwrap();
    activate(snapshot(&path));
    let mut gpu = TestUiFramebuffer::new(SIZE);
    let mut reference = None;
    for (run, count) in [0, 1, 2, 2, 1, 0].into_iter().enumerate() {
        let canvas = play(
            &dir.path().join(format!("prefs-{run}")),
            if dynamic {
                Workload::DynamicShots(count)
            } else {
                Workload::Shots(count)
            },
            &mut gpu,
            source,
        );
        assert_eq!(*reference.get_or_insert(canvas), canvas);
    }
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "set MONDRIAN_PANEL_FOOTAGE to moving video over 30 s, requires browser workers and GPU UI"]
fn web_panel_playback_preserves_drag_until_review() {
    let _guard = theme_test_guard();
    let source = footage_path();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let opacity = include_str!("../../../../../docs/extensions/examples/web-opacity.json");
    install(&path, opacity, &["--allow-edit"]).unwrap();
    activate(snapshot(&path));
    let mut gpu = TestUiFramebuffer::new(SIZE);
    let mut reference = None;
    for (run, drag) in [false, true, true, false].into_iter().enumerate() {
        let canvas = play(
            &dir.path().join(format!("prefs-{run}")),
            Workload::Opacity { drag },
            &mut gpu,
            Some(&source),
        );
        assert_eq!(*reference.get_or_insert(canvas), canvas);
    }
    ACTIVE.with(|slot| slot.take());
}
