//! Native shell interactions at physical display sizes. Does not change OS settings.
use super::*;
use crate::app::SelectedClipRef;
use crate::app_ui::runtime::UiWindowCoordinates;
use mondrian_core::TimelineTime;
use mondrian_timeline::clip::Clip;
use mondrian_ui_core::TreeWalker;
use mondrian_ui_events::EventRouter;
use mondrian_ui_renderer::command::DrawEncoder;
use std::time::Instant;

fn editing_root() -> AppUiAppRoot {
    let mut sequence = Sequence::new("UI");
    let track = &mut sequence.video_tracks[0];
    let clip = Clip::new_basic_title(
        "标题",
        mondrian_core::default_basic_title_font_family(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .expect("title");
    let selection = SelectedClipRef {
        track_id: track.id,
        clip_id: clip.id,
        is_video_track: true,
    };
    track.add_clip(clip).expect("add title");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = vec![selection];
    AppUiAppRoot::from_app_state(&state)
}

fn inspector_grab(root: &AppUiAppRoot) -> Point {
    root.dock()
        .collect_grab_zones()
        .into_iter()
        .map(|(r, _)| r.center())
        .max_by(|a, b| a.x.total_cmp(&b.x))
        .expect("splitter")
}

fn route(root: &mut AppUiAppRoot, router: &mut EventRouter, event: UiEvent) {
    let mut tree = WidgetTreeView::new(root);
    assert_eq!(
        router.route(event, &mut tree, &|_| {}),
        EventResult::Handled
    );
}

const DISPLAYS: &[(u32, u32, f64)] = &[
    (1280, 720, 1.0),
    (1366, 768, 1.25),
    (1920, 1080, 1.5),
    (2560, 1440, 1.75),
    (3840, 2160, 2.0),
    (1920, 1080, 2.0),
];

const WORKSPACES: [WorkspacePreset; 4] = [
    WorkspacePreset::Audio,
    WorkspacePreset::Color,
    WorkspacePreset::Compositing,
    WorkspacePreset::Editing,
];

#[test]
fn inspector_drag_at_native_pixel_scales() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    for &(width, height, scale) in DISPLAYS {
        let coords = UiWindowCoordinates::new(scale);
        let bounds = coords.bounds(winit::dpi::PhysicalSize::new(width, height));
        for preset in WORKSPACES {
            root.switch_workspace(preset);
            TreeWalker::layout(&mut root, bounds);
            let mut encoder = DrawEncoder::new();
            TreeWalker::paint_clipped(
                &root,
                &mut encoder,
                &theme,
                bounds,
                coords.pixels_per_point(),
            );
            assert!(!encoder.finish_scaled(coords.pixels_per_point()).is_empty());
            for (zone, _) in root.dock().collect_grab_zones() {
                assert!(bounds.contains(zone.center()));
            }
        }
        let mut router = EventRouter::new(root.id());
        let grab = inspector_grab(&root);
        let physical = |point: Point| {
            coords.point(winit::dpi::PhysicalPosition::new(
                (point.x as f64 * scale).round(),
                (point.y as f64 * scale).round(),
            ))
        };
        let end = physical(Point::new(grab.x - 40.0, grab.y));
        let modifiers = Modifiers::none();
        let button = MouseButton::Left;
        route(
            &mut root,
            &mut router,
            UiEvent::MouseDown { position: physical(grab), button, modifiers },
        );
        route(
            &mut root,
            &mut router,
            UiEvent::MouseMove { position: end, modifiers },
        );
        route(
            &mut root,
            &mut router,
            UiEvent::MouseUp { position: end, button, modifiers },
        );
        assert!((inspector_grab(&root).x - end.x).abs() < 1.0);
        eprintln!(
            "{width}x{height} @{scale}: {:.1}x{:.1} inspector={:.1}",
            bounds.width,
            bounds.height,
            bounds.width - grab.x
        );
    }
}

#[test]
#[ignore = "requires GPU and MONDRIAN_UI_CAPTURE_DIR"]
fn workspace_pixel_matrix() {
    use crate::app_ui::rendering::TestUiFramebuffer;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let output =
        PathBuf::from(std::env::var_os("MONDRIAN_UI_CAPTURE_DIR").expect("capture directory"));
    std::fs::create_dir_all(&output).expect("create capture directory");
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    for &(width, height, scale) in DISPLAYS {
        let coords = UiWindowCoordinates::new(scale);
        let bounds = coords.bounds(winit::dpi::PhysicalSize::new(width, height));
        // Pad only the readback target. The UI sees the exact window width.
        let padded = width.next_multiple_of(64);
        let mut gpu = TestUiFramebuffer::new_with_viewer_gpu((padded, height));
        for preset in WORKSPACES {
            root.switch_workspace(preset);
            TreeWalker::layout(&mut root, bounds);
            let mut encoder = DrawEncoder::new();
            encoder.draw_rect(bounds, theme.colors.background, 0.0);
            TreeWalker::paint_clipped(
                &root,
                &mut encoder,
                &theme,
                bounds,
                coords.pixels_per_point(),
            );
            let bytes = gpu.render(encoder.finish_scaled(coords.pixels_per_point()));
            let pixels: Vec<u8> = bytes
                .chunks_exact(padded as usize * 4)
                .flat_map(|row| row[..width as usize * 4].iter().copied())
                .collect();
            assert!(pixels.chunks_exact(4).any(|pixel| pixel != &pixels[..4]));
            let file = output.join(format!(
                "{preset:?}-{width}x{height}-{}.png",
                (scale * 100.0) as u32
            ));
            image::save_buffer(file, &pixels, width, height, image::ColorType::Rgba8)
                .expect("save UI capture");
        }
    }
}

#[test]
#[ignore = "manual single-threaded UI CPU comparison"]
fn shell_interaction_costs() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    let bounds = Rect::new(0.0, 0.0, 1600.0, 900.0);
    TreeWalker::layout(&mut root, bounds);
    let mut router = EventRouter::new(root.id());
    let mut text = mondrian_ui_text::TextRenderer::new();
    let modifiers = Modifiers::none();
    let button = MouseButton::Left;
    let grab = inspector_grab(&root);
    for phase in ["scroll", "drag", "switch"] {
        let mut samples = vec![];
        if phase == "drag" {
            route(
                &mut root,
                &mut router,
                UiEvent::MouseDown { position: grab, button, modifiers },
            );
        }
        for i in 0..108 {
            let start = Instant::now();
            match phase {
                "scroll" => route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseWheel {
                        delta: if i % 18 < 9 { 36.0 } else { -36.0 },
                        position: Point::new(grab.x + 18.0, grab.y),
                        modifiers,
                    },
                ),
                "drag" => route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseMove {
                        position: Point::new(grab.x + ((i % 36) as f32 - 18.0).abs() * 6.0, grab.y),
                        modifiers,
                    },
                ),
                _ => root.switch_workspace(
                    [
                        WorkspacePreset::Color,
                        WorkspacePreset::Audio,
                        WorkspacePreset::Editing,
                    ][i % 3],
                ),
            }
            let after_input = Instant::now();
            let mut encoder = DrawEncoder::new();
            TreeWalker::paint_clipped(&root, &mut encoder, &theme, bounds, 1.0);
            let commands = encoder.finish_scaled(1.0);
            let after_paint = Instant::now();
            let output = mondrian_ui_text::resolve_text_commands(commands, &mut text);
            let _uploads = text.take_pending_uploads();
            let end = Instant::now();
            if i >= 18 {
                samples.push([
                    (after_input - start).as_micros(),
                    (after_paint - after_input).as_micros(),
                    (end - after_paint).as_micros(),
                    (end - start).as_micros(),
                    output.commands.len() as u128,
                ]);
            }
        }
        if phase == "drag" {
            route(
                &mut root,
                &mut router,
                UiEvent::MouseUp { position: grab, button, modifiers },
            );
        }
        let stats = (0..5)
            .map(|index| {
                samples.sort_unstable_by_key(|s| s[index]);
                (samples[45][index], samples[85][index])
            })
            .collect::<Vec<_>>();
        eprintln!("{phase} (median,p95) input/paint/text/total us, commands: {stats:?}");
    }
}
