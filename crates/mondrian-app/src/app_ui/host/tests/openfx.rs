use super::*;

#[test]
#[ignore = "requires the native ViewerOverlayProbe and built product"]
fn native_overlay_parameter_batch_is_atomic_and_reversible() {
    use mondrian_core::automation::{ParameterValueWrite, PropertyValue};
    use mondrian_core::{
        ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTimeRange,
        WorkingColorSpace,
    };
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
        EffectFrameContext, EffectFrameExtent, EffectProjectGeometry, EffectValueFormat,
        EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    };

    const EXTENT: u32 = 32;
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, EXTENT);
    let original = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    let effect = original.effects.iter().find(|effect| effect.id == effect_id).unwrap();
    let property = |label: &str| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap_or_else(|| panic!("missing fixture parameter {label}"))
            .1
    };
    let amount = property("Amount");
    let PropertyValue::Double(initial) = *amount.static_value() else {
        panic!("fixture Amount must be a Double");
    };
    let pattern = property("Spatial Pattern");
    let PropertyValue::Bool(initial_pattern) = *pattern.static_value() else {
        panic!("fixture Spatial Pattern must be a Bool");
    };
    let level = if initial == 0.375 { 0.5 } else { 0.375 };
    let amount_write = ParameterValueWrite::Value {
        parameter: amount.address(),
        value: PropertyValue::Double(level),
    };
    let pattern_write = ParameterValueWrite::Value {
        parameter: pattern.address(),
        value: PropertyValue::Bool(!initial_pattern),
    };
    let mut stale_address = pattern.address();
    stale_address.animation_track_id = mondrian_core::AnimationTrackId::new();
    let stale_write = ParameterValueWrite::Value {
        parameter: stale_address,
        value: PropertyValue::Bool(!initial_pattern),
    };

    let render = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let context = EffectFrameContext::new(
            Rational::FPS_24,
            EffectProjectGeometry::new(EXTENT, EXTENT, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
        )
        .unwrap();
        let graph = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &clip.effects,
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
        apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(EXTENT, EXTENT),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &[[0.0; 4]; (EXTENT * EXTENT) as usize],
            ),
            &graph,
            0,
        )
        .expect("render actual native Generator")
        .pixels()
        .to_vec()
    };

    let undo_entries =
        |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let previous_entries = undo_entries(&state);
    let before = render(&state);
    let generation = state.project_author_generation();
    assert!(state
        .set_effect_parameter_values(clip_id, effect_id, &[amount_write.clone(), stale_write])
        .is_err());
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[amount_write.clone(), amount_write.clone()]
        )
        .is_err());
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(undo_entries(&state), previous_entries);

    let writes = [amount_write, pattern_write];
    assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    let after = render(&state);
    assert!(after.iter().any(|pixel| pixel[1] == level as f32));
    let patterned = after.iter().any(|pixel| pixel[0] != after[0][0]);
    assert_eq!(patterned, !initial_pattern);
    assert_ne!(before, after);
    assert!(!state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    assert_eq!(undo_entries(&state), previous_entries + 1);
    assert!(state.undo_timeline().unwrap());
    assert_eq!(undo_entries(&state), previous_entries);
    assert_eq!(render(&state), before);
    assert!(state.redo_timeline().unwrap());
    assert_eq!(render(&state), after);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and built product"]
fn native_overlay_draw_uses_the_current_cpu_raster_picture() {
    qualify_native_cpu_raster_overlay(false, false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a wgpu adapter"]
fn native_overlay_changes_only_the_current_cpu_raster_viewer_pixels() {
    qualify_native_cpu_raster_overlay(true, false);
}

#[test]
#[ignore = "requires official SDK Custom, the normal Product, and a wgpu adapter"]
fn native_legacy_overlay_changes_only_the_current_viewer_pixels() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    qualify_native_cpu_raster_overlay(true, true);
}

fn legacy_overlay_fixture(
    compare: bool,
    extent: [u32; 2],
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.CustomParamPlugin",
    )
    .unwrap();
    prepare_overlay_fixture(kind, compare, extent)
}

#[test]
#[ignore = "requires official SDK Custom and the normal Product"]
fn native_legacy_overlay_commits_one_reversible_project_gesture() {
    use crate::app_ui::openfx_pointer::OpenFxPointer;
    use mondrian_core::PropertyValue;

    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = [160, 48];
    let (mut state, clip_id, effect_id, _) = legacy_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("point"),
    );
    let point = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Bytes(value) => {
                std::str::from_utf8(value.as_slice()).unwrap().to_owned()
            }
            value => panic!("SDK Custom stored unexpected point {value:?}"),
        }
    };
    let normalized = |point: &str| -> [f64; 2] {
        point
            .split_ascii_whitespace()
            .map(|axis| axis.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics();
    let original = point(&state);
    let history_before = history(&state);
    assert_eq!(history_before.pending_entries, 0);
    let original_position = normalized(&original);

    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("legacy-overlay.toml"), bounds);
    let mut pointer = OpenFxPointer::default();
    let theme = mondrian_ui_theme::current_theme();
    let density = 2.0;
    let wait = |host: &mut AppUiHost,
                pointer: &mut OpenFxPointer,
                stage: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, density);
            let (replayed, _) = host.poll_openfx_pointer(pointer, density, false);
            assert!(
                replayed.is_empty(),
                "SDK Custom should claim its visible point"
            );
            assert!(
                Instant::now() < deadline,
                "SDK Custom Viewer did not settle: {stage}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait(&mut host, &mut pointer, "initial Draw", &|host, _| {
        host.openfx_pointer_target(density).is_some()
    });
    let (binding, projection) = host.openfx_pointer_target(density).unwrap();
    let owner = binding.frame.origin();
    let serial = host.selected_openfx_overlay_raster().unwrap().serial;
    let in_layout = |[x, y]: [f64; 2]| {
        let [x, y] = projection
            .map_point([x * f64::from(extent[0]), y * f64::from(extent[1])])
            .unwrap();
        Point::new(x as f32, y as f32)
    };
    let target = original_position.map(|axis| if axis > 0.5 { 0.25 } else { 0.75 });
    let position = in_layout(target);
    let modifiers = Modifiers::none();
    let press = UiEvent::MouseDown {
        position: in_layout(original_position),
        button: MouseButton::Left,
        modifiers,
    };
    assert!(pointer.press_live(
        &press,
        binding,
        projection,
        host.openfx_pointer_author_target(),
        &mut |binding, input| host.submit_openfx_pointer_input(binding, input)
    ));
    assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers }));
    wait(&mut host, &mut pointer, "draft Draw", &|host, _| {
        host.selected_openfx_overlay_raster()
            .is_some_and(|upload| upload.serial != serial)
    });
    let draft = point(&host.app_state());
    assert_ne!(draft, original);
    let during = history(&host.app_state());
    assert_eq!(during.pending_entries, 1);
    assert_eq!(during.undo_entries, history_before.undo_entries + 1);
    assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    assert!(host
        .presented_openfx_frame(effect_id.into())
        .is_some_and(|frame| owner.same_instance(frame.origin())));

    assert!(pointer.buffer(&UiEvent::MouseUp { position, button: MouseButton::Left, modifiers }));
    wait(&mut host, &mut pointer, "PenUp", &|_, pointer| {
        pointer.binding().is_none()
    });
    let changed = point(&host.app_state());
    assert_eq!(changed, draft);
    for (actual, expected) in normalized(&changed).into_iter().zip(target) {
        assert!(
            (actual - expected).abs() < 1e-5,
            "actual={actual}, expected={expected}"
        );
    }
    let after = history(&host.app_state());
    assert_eq!(after.pending_entries, 0);
    assert_eq!(after.undo_entries, during.undo_entries);
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(point(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(point(&host.app_state()), changed);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and normal Product"]
fn focused_openfx_keyboard_replays_declined_keys_and_rebinds_accepted_edits() {
    qualify_focused_openfx_keyboard(false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and normal Product"]
fn focused_openfx_keyboard_groups_edits_and_restores_interrupted_draft() {
    qualify_focused_openfx_keyboard(true);
}

fn qualify_focused_openfx_keyboard(grouped: bool) {
    use crate::app_ui::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use crate::app_ui::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::PropertyValue;
    use winit::keyboard::{Key, KeyCode as WinitCode, NamedKey, PhysicalKey};

    let (test, env) = if grouped {
        (
                "app_ui::host::tests::openfx::focused_openfx_keyboard_groups_edits_and_restores_interrupted_draft",
                &[("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1"), ("MONDRIAN_OPENFX_VIEWER_GROUPED_KEYS", "1")][..],
            )
    } else {
        (
                "app_ui::host::tests::openfx::focused_openfx_keyboard_replays_declined_keys_and_rebinds_accepted_edits",
                &[("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1")][..],
            )
    };
    if !crate::openfx_host::shared_frame_tests::qualification_child(test, env) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Amount"),
    );
    let amount = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Double(amount) => *amount,
            value => panic!("unexpected probe Amount {value:?}"),
        }
    };
    let authored = amount(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("keyboard-viewer.toml"), bounds);
    let mut keyboard = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let focus = Some(crate::app_ui::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let plan = |key: &str, phase| {
        let pressed = !matches!(phase, OverlayKeyPhase::Up);
        keyboard_route_plan(
            &Key::Character(key.into()),
            pressed.then_some(key),
            pressed,
            Modifiers::none(),
        )
    };
    let action = |key: &str, phase, code| KeyAction {
        physical: PhysicalKey::Code(code),
        phase,
        symbol: if key == " " { 0x20 } else { 0 },
        text: key.to_owned(),
        fallback: Some(plan(key, phase)),
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(WinitCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            !matches!(phase, OverlayKeyPhase::Up),
            Modifiers::none(),
        )),
    };
    let wait = |host: &mut AppUiHost,
                keyboard: &mut OpenFxViewerInput,
                stage: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, keyboard) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            let actual =
                crate::app_ui::shell::find_viewer_surface(host.active_root()).unwrap().id();
            assert_eq!(
                Some(actual),
                focus,
                "same Viewer panel must retain its routing identity on refresh"
            );
            replay.extend(
                keyboard.poll(host, focus, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("unexpected pointer fallback")
                    };
                    plan
                }),
            );
            assert!(
                Instant::now() < deadline,
                "OpenFX keyboard did not settle: {stage}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };

    wait(&mut host, &mut keyboard, "first Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(!keyboard.offer_action(
        &host,
        None,
        1.0,
        action("β", OverlayKeyPhase::Down, WinitCode::KeyB)
    ));
    assert!(keyboard.offer_action(
        &host,
        focus,
        1.0,
        action(" ", OverlayKeyPhase::Down, WinitCode::Space)
    ));
    assert!(keyboard.offer_action(
        &host,
        focus,
        1.0,
        action(" ", OverlayKeyPhase::Up, WinitCode::Space)
    ));
    assert_eq!(
        wait(&mut host, &mut keyboard, "declined key", &|_, keys| !keys
            .owns_input()),
        [
            plan(" ", OverlayKeyPhase::Down),
            plan(" ", OverlayKeyPhase::Up)
        ]
    );
    assert_eq!(amount(&host.app_state()), authored);
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|entry| *entry == "key-declined")
            .count(),
        1
    );

    let owner = host.openfx_pointer_target(1.0).unwrap().0.frame.origin();
    use OverlayKeyPhase::{Down, Repeat, Up};
    for key in [shift(Down), action("β", Down, WinitCode::KeyB)] {
        assert!(keyboard.offer_action(&host, focus, 1.0, key));
    }
    let mut replay = Vec::new();
    if grouped {
        replay.extend(wait(
            &mut host,
            &mut keyboard,
            "first grouped update",
            &|host, _| amount(&host.app_state()) == 0.625,
        ));
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
        let mut pointer = crate::app_ui::openfx_pointer::OpenFxPointer::default();
        host.poll_openfx_pointer(&mut pointer, 1.0, false);
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    }
    for key in [
        action("β", Repeat, WinitCode::KeyB),
        shift(Up),
        action("β", Up, WinitCode::KeyB),
    ] {
        assert!(keyboard.offer_action(&host, focus, 1.0, key));
    }
    replay.extend(wait(
        &mut host,
        &mut keyboard,
        "accepted overlapping keys",
        &|_, keys| !keys.owns_input(),
    ));
    assert_eq!(
        replay,
        [shift(Down).fallback.unwrap(), shift(Up).fallback.unwrap()]
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(amount(&host.app_state()), 0.75);
    let actions = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        actions
            .lines()
            .filter(|entry| matches!(
                *entry,
                "shift-down" | "key-down" | "key-repeat" | "shift-up" | "key-up"
            ))
            .collect::<Vec<_>>(),
        ["shift-down", "key-down", "key-repeat", "shift-up", "key-up"],
    );
    wait(&mut host, &mut keyboard, "final Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(owner.same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));

    if grouped {
        assert!(keyboard.offer_action(&host, focus, 1.0, shift(Down)));
    }
    assert!(keyboard.offer_action(&host, focus, 1.0, action("β", Down, WinitCode::KeyB)));
    if grouped {
        assert_eq!(
            wait(
                &mut host,
                &mut keyboard,
                "live draft before focus loss",
                &|host, _| { amount(&host.app_state()) == 0.625 }
            ),
            [shift(Down).fallback.unwrap()],
        );
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    }
    assert!(keyboard.offer_action(&host, None, 1.0, action("β", Up, WinitCode::KeyB)));
    assert!(
        wait(&mut host, &mut keyboard, "focus loss", &|_, keys| !keys
            .owns_input())
        .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|entry| *entry == "key-down")
            .count(),
        if grouped { 2 } else { 1 }
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(amount(&host.app_state()), 0.75);

    host.dispatch_editor_action(Action::Undo).unwrap();
    if !grouped {
        assert_eq!(amount(&host.app_state()), 0.625);
        host.dispatch_editor_action(Action::Undo).unwrap();
    }
    assert_eq!(amount(&host.app_state()), authored);
    if grouped {
        host.dispatch_editor_action(Action::Redo).unwrap();
        assert_eq!(amount(&host.app_state()), 0.75);
    }
}

#[test]
#[ignore = "requires native ViewerOverlayProbe and matching Product"]
fn openfx_viewer_interleaves_shift_and_pen_in_one_native_focus() {
    check_openfx_viewer_mixed_input(
        "app_ui::host::tests::openfx::openfx_viewer_interleaves_shift_and_pen_in_one_native_focus",
        false,
    );
}

#[test]
#[ignore = "requires native OpenFX Viewer fixture and normal Product"]
fn openfx_viewer_inherits_a_modifier_held_before_focus() {
    check_openfx_viewer_mixed_input(
        "app_ui::host::tests::openfx::openfx_viewer_inherits_a_modifier_held_before_focus",
        true,
    );
}

fn check_openfx_viewer_mixed_input(test: &str, preheld: bool) {
    use crate::app_ui::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use crate::app_ui::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::PropertyValue;
    use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[
            ("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1"),
            ("MONDRIAN_OPENFX_VIEWER_MIXED_INPUT", "1"),
        ],
    ) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Amount"),
    );
    let amount = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Double(amount) => *amount,
            value => panic!("unexpected probe Amount {value:?}"),
        }
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let original = amount(&state);
    let mut host = native_choice_host(state, directory.path().join("mixed-viewer.toml"), bounds);
    let initial_history = host.app_state().authoring_history().unwrap().diagnostics();
    let mut input = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let viewer = Some(crate::app_ui::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let wait = |host: &mut AppUiHost,
                input: &mut OpenFxViewerInput,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, input) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            replay.extend(
                input.poll(host, viewer, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("native drag escaped to widget")
                    };
                    plan
                }),
            );
            assert!(
                Instant::now() < deadline,
                "mixed OpenFX Viewer input did not settle"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };
    wait(&mut host, &mut input, &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
    let position = |fraction: f64| {
        let [x, y] = projection
            .map_point([fraction * f64::from(extent), 0.5 * f64::from(extent)])
            .unwrap();
        Point::new(x as f32, y as f32)
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(KeyCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            matches!(phase, OverlayKeyPhase::Down),
            Modifiers::none(),
        )),
    };
    let modifiers = Modifiers::none();
    let initial_focus = viewer.filter(|_| !preheld);
    assert_eq!(
        input.offer_action(&host, initial_focus, 1.0, shift(OverlayKeyPhase::Down)),
        !preheld
    );
    assert!(input.offer_pointer(
        &host,
        viewer,
        1.0,
        &UiEvent::MouseDown {
            position: position(0.5),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(0.6), modifiers }
    ));
    assert!(input.offer_action(&host, viewer, 1.0, shift(OverlayKeyPhase::Up)));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(0.7), modifiers }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseUp {
            position: position(0.75),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    let replay = wait(&mut host, &mut input, &|_, input| !input.owns_input());
    let mut expected = Vec::new();
    if !preheld {
        expected.push(shift(OverlayKeyPhase::Down).fallback.unwrap());
    }
    expected.push(shift(OverlayKeyPhase::Up).fallback.unwrap());
    assert_eq!(replay, expected);
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    let actions = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        actions
            .lines()
            .filter(|line| matches!(*line, "focus-gain" | "focus-loss")
                || line.starts_with("mixed-")
                || line.starts_with("shift-"))
            .collect::<Vec<_>>(),
        [
            "focus-gain",
            "shift-down",
            "mixed-down",
            "mixed-constrained",
            "shift-up",
            "mixed-free",
            "mixed-up",
            "focus-loss",
        ]
    );
    assert_eq!(amount(&host.app_state()), 0.75);
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        initial_history.undo_entries + 1
    );
    wait(&mut host, &mut input, &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(binding
        .frame
        .origin()
        .same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(amount(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(amount(&host.app_state()), 0.75);
}

#[test]
#[ignore = "requires published Natron Misc Transform 1.0, normal Product, and legacy GL"]
fn published_openfx_transform_constrains_and_releases_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::openfx::published_openfx_transform_constrains_and_releases_viewer_drag",
        0,
        false,
    );
}

#[test]
#[ignore = "requires published Natron Misc Transform 1.0, normal Product, and legacy GL"]
fn published_openfx_transform_inherits_held_shift_during_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::openfx::published_openfx_transform_inherits_held_shift_during_viewer_drag",
        0,
        true,
    );
}

#[test]
#[ignore = "requires upstream Natron Misc Transform 1.1 with DrawSuite and normal Product"]
fn upstream_openfx_transform_drawsuite_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::openfx::upstream_openfx_transform_drawsuite_viewer_drag",
        1,
        true,
    );
}

fn check_published_openfx_transform_drag(test: &str, minor: u32, preheld: bool) {
    use crate::app_ui::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use crate::app_ui::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::{automation::ParameterValueWrite, PropertyValue};
    use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

    if !crate::openfx_host::shared_frame_tests::qualification_child(test, &[]) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSFORM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let identifier = "net.sf.openfx.TransformPlugin";
    let descriptor = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == identifier)
        .unwrap();
    assert_eq!(
        (descriptor.version_major, descriptor.version_minor),
        (1, minor)
    );
    let effect =
        crate::openfx_effect::register_selected_openfx_filter(&helper, &inspection, identifier)
            .unwrap();
    let extent = 256;
    let (mut state, clip_id, effect_id, _) = prepare_overlay_fixture(effect, false, [extent; 2]);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = |parameter| {
        mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(parameter),
        )
    };
    let effect_data = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap()
            .properties
            .clone()
    };
    let base = f64::from(extent);
    let translate = path("translate");
    let set = |name, value| ParameterValueWrite::Value {
        parameter: effect_data(&state).property(&path(name)).unwrap().address(),
        value,
    };
    let center = [base / 2.0; 2];
    let original = [base / 16.0, 0.0];
    let writes = [
        set("center", PropertyValue::DoubleVec2(center)),
        set("translate", PropertyValue::DoubleVec2(original)),
        set("interactive", PropertyValue::Bool(true)),
    ];
    assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    let read = |state: &AppState| {
        let PropertyValue::DoubleVec2(value) =
            *effect_data(state).property(&translate).unwrap().static_value()
        else {
            panic!("Natron Transform Translate must be a Double2");
        };
        value
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(
        state,
        directory.path().join("natron-transform.toml"),
        bounds,
    );
    let history = host.app_state().authoring_history().unwrap().diagnostics();
    let mut input = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let viewer = Some(crate::app_ui::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let wait = |host: &mut AppUiHost,
                input: &mut OpenFxViewerInput,
                label: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, input) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            replay.extend(
                input.poll(host, viewer, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("Natron did not claim its center handle at {label}")
                    };
                    plan
                }),
            );
            assert!(
                    Instant::now() < deadline,
                    "Natron Transform did not settle at {label}; frame={:?}, requested_overlay={}, Translate={:?}",
                    host.presented_openfx_frame(effect_id.into()),
                    host.openfx_overlay_selection.is_some(),
                    read(&host.app_state()),
                );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };
    wait(&mut host, &mut input, "Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    let expects_raster = minor == 0;
    assert_eq!(
        host.selected_openfx_overlay_raster().is_some(),
        expects_raster
    );
    let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
    let position = |dx, dy| {
        let [x, y] = projection.map_point([center[0] + original[0] + dx, center[1] + dy]).unwrap();
        Point::new(x as f32, y as f32)
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(KeyCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            matches!(phase, OverlayKeyPhase::Down),
            Modifiers::none(),
        )),
    };
    let modifiers = Modifiers::none();
    let dx = base / 8.0;
    let dy = base / 16.0;
    let initial_focus = viewer.filter(|_| !preheld);
    assert_eq!(
        input.offer_action(&host, initial_focus, 1.0, shift(OverlayKeyPhase::Down)),
        !preheld
    );
    assert!(input.offer_pointer(
        &host,
        viewer,
        1.0,
        &UiEvent::MouseDown {
            position: position(0.0, 0.0),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(dx, dy), modifiers }
    ));
    let expected_down = (!preheld).then(|| shift(OverlayKeyPhase::Down).fallback.unwrap());
    assert_eq!(
        wait(
            &mut host,
            &mut input,
            "constrained motion",
            &|host, _| read(&host.app_state())[0] != original[0]
        ),
        expected_down.into_iter().collect::<Vec<_>>(),
    );
    let horizontal = read(&host.app_state());
    assert!(
        (horizontal[0] - original[0] - dx).abs() < 1.0 && (horizontal[1] - original[1]).abs() < 1.0,
        "Shift did not constrain Translate: {horizontal:?}"
    );
    assert!(input.offer_action(&host, viewer, 1.0, shift(OverlayKeyPhase::Up)));
    let end = position(2.0 * dx, 2.0 * dy);
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: end, modifiers }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseUp {
            position: end,
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert_eq!(
        wait(
            &mut host,
            &mut input,
            "unconstrained motion and release",
            &|_, input| !input.owns_input()
        ),
        [shift(OverlayKeyPhase::Up).fallback.unwrap()]
    );
    let settled = read(&host.app_state());
    assert!(
        (settled[0] - original[0] - 2.0 * dx).abs() < 1.0
            && (settled[1] - original[1] - dy).abs() < 1.0,
        "releasing Shift did not restore both axes: {settled:?}"
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history.undo_entries + 1
    );
    wait(&mut host, &mut input, "final Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert_eq!(
        host.selected_openfx_overlay_raster().is_some(),
        expects_raster
    );
    assert!(binding
        .frame
        .origin()
        .same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), settled);
}

fn qualify_native_cpu_raster_overlay(verify_pixels: bool, legacy: bool) {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    let (state, clip_id, effect_id, comparison_still) = if legacy {
        legacy_overlay_fixture(verify_pixels, [160, 48])
    } else {
        authored_overlay_fixture(verify_pixels, 16)
    };
    let occurrence = effect_id.into();

    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-raster-overlay"),
    );
    let (layout_width, layout_height, density) = if legacy {
        (2048, 900, 2)
    } else {
        (1472, 900, 1)
    };
    let framebuffer_size = (layout_width * density, layout_height * density);
    let density = density as f32;
    let bounds = Rect::new(0.0, 0.0, layout_width as f32, layout_height as f32);
    TreeWalker::layout(host.active_root_mut(), bounds);
    host.request_viewer_cpu_fallback("exercise the Window's real CPU raster fallback");
    host.refresh_window_preview_state();
    let wait_until = |host: &mut AppUiHost,
                      stage: &str,
                      condition: &mut dyn FnMut(&AppUiHost) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            host.poll_background_tasks(bounds);
            if condition(host) {
                break;
            }
            if Instant::now() >= deadline {
                let preview = host.preview_service.diagnostics();
                let presentation = host.window_preview_state.borrow();
                let state = match &*presentation {
                    ViewerPreviewState::Ready(_) => "ready",
                    ViewerPreviewState::Stale(_) => "stale",
                    _ => "no visible frame",
                };
                panic!("{stage} did not settle: {state}, selected={}, composited={}, last_failure={:?}",
                        host.openfx_overlay_selection.is_some(),
                        preview.composite_color_path_summary().composite_plans(),
                        preview.last_gpu_loading_reason);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait_until(&mut host, "CPU raster publication", &mut |host| {
        host.presented_openfx_frame(occurrence).is_some()
    });
    if verify_pixels {
        // Selecting through the real route installs the native Inspector
        // section. A refresh must bind a replacement still ticket after
        // the initial raster's ticket has already been consumed.
        use crate::app::product_action::{VisualEffectProductAction, VisualEffectTargetPayload};
        let actions = PendingUiActions::default();
        actions.push(
            ProductAction::VisualEffect(VisualEffectProductAction::Select(
                VisualEffectTargetPayload { clip_id, effect_id },
            ))
            .into_external_action(),
        );
        let before = host.presented_openfx_frame(occurrence).unwrap();
        assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
        host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
        host.sync_native_visual_gui_presence();
        assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_some());
        host.refresh_if_dirty(bounds);
        wait_until(
            &mut host,
            "CPU raster after Inspector activation",
            &mut |host| {
                host.presented_openfx_frame(occurrence).is_some_and(|frame| frame != before)
            },
        );
    } else {
        host.app_state.borrow_mut().select_effect_by_id(clip_id, effect_id).unwrap();
        TreeWalker::layout(host.active_root_mut(), bounds);
    }

    let frame = host.presented_openfx_frame(occurrence).unwrap();
    assert_eq!(frame.worker(), ViewerOverlayWorker::CpuFallback);
    assert!(matches!(
        *host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(ViewerFrameContent::Raster(_))
    ));
    let theme = mondrian_ui_theme::current_theme();
    let mut framebuffer =
        verify_pixels.then(|| crate::app_ui::rendering::TestUiFramebuffer::new(framebuffer_size));
    let mut capture = |host: &AppUiHost| {
        framebuffer.as_mut().map(|framebuffer| {
            framebuffer.sync_openfx_overlay_texture(host.selected_openfx_overlay_raster());
            let mut encoder = mondrian_ui_renderer::DrawEncoder::new();
            TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, density);
            framebuffer.render(encoder.finish_scaled(density))
        })
    };
    host.update_selected_openfx_overlay(&theme, density);
    let binding = host
        .openfx_overlay_selection
        .as_ref()
        .expect("selected raster overlay")
        .binding
        .clone();
    if verify_pixels {
        wait_until(&mut host, "CPU raster Draw", &mut |host| {
            host.preview_service.has_viewer_overlay_draw()
        });
        // Capture both sides of the paint-turn consumer without polling
        // unrelated UI background tasks between framebuffer snapshots.
        let before = capture(&host).unwrap();
        host.update_selected_openfx_overlay(&theme, density);
        assert!(
            host.openfx_pointer_target(density).is_some(),
            "the actual Draw must install a Viewer overlay"
        );
        if legacy {
            let extent = host.selected_openfx_overlay_raster().unwrap().raster.extent;
            assert!(
                extent[0] > 2048,
                "exercise a real overlay wider than the UI atlas: {extent:?}"
            );
        }
        let with_overlay = capture(&host).unwrap();
        let viewer = host.viewer_presentation_geometry(density).unwrap().visible_rect;
        let set_comparison = |host: &mut AppUiHost, still_id| {
            use crate::app::product_action::{
                GalleryComparisonLayout, GallerySetComparisonPayload,
            };
            let actions = PendingUiActions::default();
            actions.push(crate::app::ui_actions::gallery_set_comparison_action(
                GallerySetComparisonPayload {
                    still_id,
                    layout: GalleryComparisonLayout::WipeVertical { position: 0.25 },
                },
            ));
            host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
            assert_eq!(
                host.app_state.borrow().gallery_comparison().map(|reference| reference.still_id),
                still_id,
            );
            assert!(host.app_state.borrow().primary_selected_effect().is_some());
            assert_eq!(host.presented_openfx_frame(occurrence), Some(frame));
            host.update_selected_openfx_overlay(&theme, density);
        };
        set_comparison(&mut host, comparison_still);
        assert!(host.openfx_overlay_selection.is_none());
        assert!(!host.preview_service.has_viewer_overlay_draw());
        let compared = capture(&host).unwrap();
        // Inspect well inside the frozen side, away from the split marker.
        let x = ((viewer.x + viewer.width / 8.0) * density) as usize;
        let y = ((viewer.y + viewer.height / 2.0) * density) as usize;
        let sample = (y * framebuffer_size.0 as usize + x) * 4;
        assert_ne!(compared[sample..sample + 4], before[sample..sample + 4]);
        drop(compared);

        set_comparison(&mut host, None);
        assert!(host.openfx_overlay_selection.is_some());
        wait_until(&mut host, "CPU raster Draw after comparison", &mut |host| {
            host.preview_service.has_viewer_overlay_draw()
        });
        host.update_selected_openfx_overlay(&theme, density);
        let restored = capture(&host).unwrap();
        host.app_state.borrow_mut().clear_selection();
        host.update_selected_openfx_overlay(&theme, density);
        assert!(host.openfx_overlay_selection.is_none());
        let cleared = capture(&host).unwrap();
        let differs = |a: &[u8], b: &[u8]| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1);
        // The renderer's conservative GPU scissor includes pixels whose
        // cells intersect the fractional Viewer bounds.
        let left = (viewer.x * density).floor() as u32;
        let right = ((viewer.x + viewer.width) * density).ceil() as u32;
        let top = (viewer.y * density).floor() as u32;
        let bottom = ((viewer.y + viewer.height) * density).ceil() as u32;
        let mut changed_pixels = 0;
        for (index, (((before, drawn), cleared), restored)) in before
            .chunks_exact(4)
            .zip(with_overlay.chunks_exact(4))
            .zip(cleared.chunks_exact(4))
            .zip(restored.chunks_exact(4))
            .enumerate()
        {
            let x = index as u32 % framebuffer_size.0;
            let y = index as u32 / framebuffer_size.0;
            let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
            if differs(before, drawn) {
                assert!(inside, "overlay painted outside Viewer {viewer:?} at ({x}, {y}): {before:?} -> {drawn:?}");
                changed_pixels += 1;
            }
            if inside {
                assert!(
                    !differs(before, cleared),
                    "overlay survived deselection at ({x}, {y})"
                );
                assert!(
                    !differs(drawn, restored),
                    "overlay failed to return at ({x}, {y})"
                );
            }
        }
        assert!(
            changed_pixels > 0,
            "native Draw never reached the Viewer framebuffer"
        );
    } else {
        let mut drawn = None;
        wait_until(&mut host, "CPU raster Draw", &mut |host| {
            drawn = host.preview_service.take_viewer_overlay_draw(&binding);
            drawn.is_some()
        });
        let draw = drawn.unwrap();
        assert!(matches!(
            draw.completion.result,
            crate::openfx_host::OverlayResult::Drawn { .. }
        ));
        assert!(draw.projection.is_some());
    }

    let visible = host.window_preview_state.replace(test_window_raster("different-picture"));
    assert!(host.presented_openfx_frame(occurrence).is_none());
    host.window_preview_state.replace(visible);
    let mut state = host.app_state.borrow_mut();
    let next = state.current_frame() + 1;
    state.seek(next).unwrap();
    drop(state);
    assert!(host.presented_openfx_frame(occurrence).is_none());
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a Viewer GPU adapter"]
fn native_overlay_draw_matches_the_registered_gpu_viewer_texture() {
    qualify_native_gpu_viewer(false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a Viewer GPU adapter"]
fn native_live_viewer_gesture_updates_pixels_and_restores_or_seals_once() {
    qualify_native_gpu_viewer(true);
}

#[test]
#[ignore = "requires ViewerOverlayProbe with private sync app mode, built Product, and a GPU adapter"]
fn native_viewer_private_sync_joins_save_and_undo() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").as_deref(),
        Ok("app")
    );
    qualify_native_gpu_viewer(true);
}

#[test]
#[ignore = "requires ViewerOverlayProbe command fixture, built Product, and a Viewer GPU adapter"]
fn native_private_sync_precedes_explicit_project_and_clip_snapshots() {
    let mode = std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").unwrap();
    assert!(mode.starts_with("command-ui-"));
    qualify_native_gpu_viewer(false);
}

fn qualify_explicit_openfx_persistence(
    host: &mut AppUiHost,
    bounds: Rect,
    clip_id: mondrian_core::ClipId,
    effect_id: mondrian_core::EffectId,
    mode: &str,
) {
    use mondrian_core::PropertyValue;
    let author = host.openfx_pointer_author_target().expect("selected native author");
    let frame = host.presented_openfx_frame(effect_id.into()).expect("published native owner");
    assert!(host
        .root
        .native_visual_gui_registry()
        .owns_open_editor(&author.view, frame.origin().processor_owner(),));
    if matches!(mode, "command-ui-text" | "command-ui-text-unbound") {
        qualify_explicit_openfx_text_save(
            host,
            bounds,
            clip_id,
            effect_id,
            mode == "command-ui-text",
        );
        return;
    }
    let numeric = mode == "command-ui-numeric";
    let parameter = if numeric { "Amount" } else { "Private State" };
    let initial = if numeric {
        PropertyValue::Double(0.25)
    } else {
        PropertyValue::Text("committed".into())
    };
    let value = |state: &AppState, clip_id| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = &clip.effects[0];
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect.id,
            &crate::openfx_effect::openfx_parameter_path(parameter),
        );
        let property = effect.properties.property(&path).unwrap();
        assert!(property.descriptor.ui_metadata.hidden_in_inspector);
        property.static_value().clone()
    };
    assert_eq!(value(&host.app_state(), clip_id), initial);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("explicit-private.mdp");
    let action = if mode == "command-ui-copy" {
        Action::Copy
    } else {
        Action::SaveProjectAs(target.clone())
    };
    host.dispatch_editor_action(action).unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    assert_eq!(value(&host.app_state(), clip_id), initial);
    assert!(!target.exists());
    if mode == "command-ui-race" {
        std::fs::write(&target, b"created after confirmation").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        host.poll_background_tasks(bounds);
        let state = host.app_state();
        if host.pending_openfx_state_command.is_none() {
            let finished = match mode {
                "command-ui-copy" => state.has_clip_clipboard(),
                "command-ui-fail" | "command-ui-race" => {
                    state.status_hint().is_some_and(|(_, is_error)| *is_error)
                }
                _ => state.current_project_path() == Some(target.as_path()),
            };
            if finished {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "explicit persistence did not settle"
        );
        drop(state);
        std::thread::sleep(Duration::from_millis(3));
    }
    if mode == "command-ui-fail" {
        assert!(!target.exists());
        assert_eq!(
            value(&host.app_state(), clip_id),
            PropertyValue::Text("committed".into())
        );
        return;
    }
    let synced = if numeric {
        PropertyValue::Double(0.6250000000000001)
    } else {
        PropertyValue::Text("opaque-β\nline 2".into())
    };
    assert_eq!(value(&host.app_state(), clip_id), synced);
    if mode == "command-ui-copy" {
        let mut state = host.app_state.borrow_mut();
        assert_eq!(state.paste_clip_clipboard_at_frame(96).unwrap(), 1);
        let pasted = state.primary_selected_clip().unwrap().clip_id;
        assert_ne!(pasted, clip_id);
        assert_eq!(value(&state, pasted), synced);
    } else if mode == "command-ui-race" {
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"created after confirmation"
        );
    } else {
        let mut reopened = AppState::new();
        reopened.open_project_file(target).unwrap();
        assert_eq!(value(&reopened, clip_id), synced);
        reopened.close_project().unwrap();
    }
}

fn qualify_explicit_openfx_text_save(
    host: &mut AppUiHost,
    bounds: Rect,
    clip_id: mondrian_core::ClipId,
    effect_id: mondrian_core::EffectId,
    already_saved: bool,
) {
    use mondrian_core::{ParameterResourceReference, PropertyValue};
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("plugin-state.mdp");
    let resource = directory.path().join("sync-resource.dat");
    std::fs::write(&resource, b"OpenFX state resource fixture").unwrap();
    let project_before = host.app_state().current_project_path().map(Path::to_path_buf);
    let archived_before = if already_saved {
        host.app_state.borrow_mut().save_project_file_as(target.clone()).unwrap();
        Some(std::fs::read(&target).unwrap())
    } else {
        assert!(project_before
            .as_deref()
            .and_then(Path::parent)
            .is_none_or(|parent| !parent.is_absolute()));
        None
    };
    let state_values = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        ["Private Text", "Private Resource"].map(|name| {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect.id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            let property = effect.properties.property(&path).unwrap();
            assert!(property.descriptor.ui_metadata.hidden_in_inspector);
            property.static_value().clone()
        })
    };
    let initial = [
        PropertyValue::Text(String::new()),
        PropertyValue::Resource(ParameterResourceReference::Unbound),
    ];
    assert_eq!(state_values(&host.app_state()), initial);
    host.dispatch_editor_action(if already_saved {
        Action::SaveProject
    } else {
        Action::SaveProjectAs(target.clone())
    })
    .unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    assert_eq!(state_values(&host.app_state()), initial);
    let deadline = Instant::now() + Duration::from_secs(8);
    let Some(before) = archived_before else {
        // Observe the status at the synchronization boundary, before
        // unrelated background producers publish their next status.
        while !host.poll_openfx_state_command() {
            assert!(Instant::now() < deadline, "OpenFX rejection did not settle");
            std::thread::sleep(Duration::from_millis(3));
        }
        let state = host.app_state();
        assert!(state.status_hint().is_some_and(|(_, error)| *error));
        assert_eq!(state.current_project_path(), project_before.as_deref());
        assert!(
            !target.exists(),
            "a relative path needs an absolute project directory"
        );
        assert_eq!(state_values(&state), initial);
        return;
    };
    assert_eq!(std::fs::read(&target).unwrap(), before);
    loop {
        host.poll_background_tasks(bounds);
        if host.pending_openfx_state_command.is_none()
            && std::fs::read(&target).is_ok_and(|after| after != before)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OpenFX text synchronization did not settle"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    let synced = [
        PropertyValue::Text("staged-β\nsecond line".to_owned()),
        PropertyValue::Resource(ParameterResourceReference::ExternalFile { path: resource.into() }),
    ];
    assert_eq!(state_values(&host.app_state()), synced);
    let mut reopened = AppState::new();
    reopened.open_project_file(target).unwrap();
    assert_eq!(state_values(&reopened), synced);
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires official SDK Custom, the normal Product, and a Viewer GPU adapter"]
fn legacy_overlay_rebinds_to_the_current_gpu_viewer_texture() {
    qualify_native_gpu_overlay(false, true);
}

fn qualify_native_gpu_viewer(live: bool) {
    qualify_native_gpu_overlay(live, false);
}

fn qualify_native_gpu_overlay(live: bool, legacy: bool) {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    use crate::app_ui::rendering::TestUiFramebuffer;
    use mondrian_ui_renderer::{DrawEncoder, ExternalTextureKey};

    let (mut state, clip_id, effect_id, _) = if legacy {
        legacy_overlay_fixture(false, [160, 48])
    } else {
        authored_overlay_fixture(false, 64)
    };
    let sync_mode = if legacy {
        Err(std::env::VarError::NotPresent)
    } else {
        std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC")
    };
    if sync_mode.as_deref() == Ok("command-ui-text-unbound") {
        state.test_set_project_path(PathBuf::from("unbound-fixture.mdp"));
    }
    let equivalent_directory = (sync_mode.as_deref() == Ok("command-ui-text-equivalent"))
        .then(|| tempfile::tempdir().unwrap());
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
    if !legacy {
        let pattern_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == "Spatial Pattern")
            .map(|(path, _)| path.to_owned())
            .expect("native pattern parameter");
        effect
            .properties
            .set_static_value(&pattern_path, mondrian_core::PropertyValue::Bool(true))
            .expect("enable asymmetric native picture");
    }
    if let Some(directory) = &equivalent_directory {
        use mondrian_core::{ParameterResourceReference, PropertyValue};
        let resource = directory.path().join("sync-resource.dat");
        std::fs::write(&resource, b"OpenFX equivalent resource fixture").unwrap();
        for (name, value) in [
            (
                "Private Text",
                PropertyValue::Text("staged-β\nsecond line".into()),
            ),
            (
                "Private Resource",
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: resource.into(),
                }),
            ),
        ] {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            effect.properties.set_static_value(&path, value).unwrap();
        }
        state.save_project_file_as(directory.path().join("existing.mdp")).unwrap();
    }
    if live {
        use crate::app::product_action::ViewerSetPreviewResolutionScalePayload;
        // Compare with Export at the same resolution regardless of the product default.
        state
            .dispatch_action(
                crate::app::ui_actions::viewer_set_preview_resolution_scale_action(
                    ViewerSetPreviewResolutionScalePayload { scale: 1.0 },
                ),
            )
            .unwrap();
    }
    state.select_effect_by_id(clip_id, effect_id).expect("select fixture effect");
    let occurrence = effect_id.into();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-gpu-overlay"),
    );
    let size = (1472, 900);
    let bounds = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let mut framebuffer = TestUiFramebuffer::new_with_viewer_gpu(size);
    let prepare_picture = |host: &mut AppUiHost| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match host.gpu_preview_frame_for_current_state() {
                PreviewGpuFrameState::Ready(frame) => break frame,
                PreviewGpuFrameState::Loading => {}
                _ => panic!("native Generator could not prepare an ordinary GPU picture"),
            }
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "native GPU Viewer frame did not become ready"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let register_picture = |host: &AppUiHost,
                            framebuffer: &mut TestUiFramebuffer,
                            frame: &mut PreviewGpuFrame,
                            spatial,
                            key| {
        if legacy {
            framebuffer.register_heterogeneous_viewer_frame(host, frame, spatial, key)
        } else {
            framebuffer.register_viewer_frame(frame, spatial, key)
        }
    };
    let mut frame = prepare_picture(&mut host);
    assert!(host.presented_openfx_frame(occurrence).is_none());
    assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
    let spatial = host.viewer_presentation_geometry(1.0).expect("laid-out Viewer").presentation;
    let key = ExternalTextureKey::new("native-overlay-gpu-texture").unwrap();
    let _output = register_picture(&host, &mut framebuffer, &mut frame, spatial, key.clone());
    assert!(matches!(
        host.set_external_viewer_frame(&frame, key.as_str(), spatial),
        FramePresentationDisposition::Presented(_)
    ));
    host.refresh_if_dirty(bounds);
    let visible = host.presented_openfx_frame(occurrence).expect("published native frame origin");
    if let Ok(mode) = sync_mode
        && mode.starts_with("command-ui-")
    {
        if mode == "command-ui-text-equivalent" {
            let author = host.openfx_pointer_author_target().unwrap();
            host.dispatch_editor_action(Action::Copy).unwrap();
            assert!(host.pending_openfx_state_command.is_some());
            let deadline = Instant::now() + Duration::from_secs(8);
            while !host.app_state().has_clip_clipboard() {
                host.poll_background_tasks(bounds);
                assert!(
                    Instant::now() < deadline,
                    "OpenFX equivalent resource Copy did not finish"
                );
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(host.pending_openfx_state_command.is_none());
            assert!(host.app_state().native_visual_author_view_is_current(&author.view));
        } else {
            qualify_explicit_openfx_persistence(&mut host, bounds, clip_id, effect_id, &mode);
        }
        if matches!(
            mode.as_str(),
            "command-ui-text" | "command-ui-text-equivalent"
        ) {
            let frame = prepare_picture(&mut host);
            assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
            let spatial = host.viewer_presentation_geometry(1.0).unwrap().presentation;
            let key = ExternalTextureKey::new("native-openfx-restored-resources").unwrap();
            let _output = framebuffer.register_viewer_frame(&frame, spatial, key.clone());
            assert!(matches!(
                host.set_external_viewer_frame(&frame, key.as_str(), spatial),
                FramePresentationDisposition::Presented(_)
            ));
            let restored = host.presented_openfx_frame(occurrence).unwrap();
            assert!(!restored.origin().same_instance(visible.origin()));
            let log = std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap();
            assert!(std::fs::read_to_string(log)
                .unwrap()
                .lines()
                .any(|line| line == "private-resource-ready"));
        }
        return;
    }
    // The filter uses the visual execution worker and keeps its owner
    // across the CPU-prefix → GPU-suffix hand-off.
    let worker = if legacy {
        ViewerOverlayWorker::VisualExecution
    } else {
        ViewerOverlayWorker::CpuFallback
    };
    assert_eq!(visible.worker(), worker);

    let theme = mondrian_ui_theme::current_theme();
    let capture = |host: &AppUiHost, framebuffer: &mut TestUiFramebuffer| {
        framebuffer.sync_openfx_overlay_texture(host.selected_openfx_overlay_raster());
        let mut encoder = DrawEncoder::new();
        TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, 1.0);
        framebuffer.render(encoder.finish_scaled(1.0))
    };
    let picture_pixel = |pixels: &[u8], viewer: Rect, [u, v]: [f32; 2]| {
        let x = (viewer.x + viewer.width * u).floor() as usize;
        let y = (viewer.y + viewer.height * v).floor() as usize;
        let index = (y * size.0 as usize + x) * 4;
        <[u8; 4]>::try_from(&pixels[index..index + 4]).unwrap()
    };
    let before = capture(&host, &mut framebuffer);
    let viewer = host.viewer_presentation_geometry(1.0).unwrap().visible_rect;
    let top_left = picture_pixel(&before, viewer, [0.25, 0.25]);
    let top_right = picture_pixel(&before, viewer, [0.75, 0.25]);
    let bottom_left = picture_pixel(&before, viewer, [0.25, 0.75]);
    assert_eq!(top_left[3], 255);
    if !legacy {
        assert!(
            top_right[0] > top_left[0],
            "fixture has a horizontal red step"
        );
        assert!(
            bottom_left[1] > top_left[1],
            "fixture has a vertical green step"
        );
    }

    host.update_selected_openfx_overlay(&theme, 1.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.preview_service.has_viewer_overlay_draw() {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "native GPU Viewer Draw did not arrive"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    // Stall the consumer through a whole native execution budget after
    // the worker has replied. The same texture and geometry still own it.
    std::thread::sleep(crate::app::preview_viewer_overlay::VIEWER_OVERLAY_DRAW_BUDGET);
    assert!(host.preview_service.has_viewer_overlay_draw());
    host.update_selected_openfx_overlay(&theme, 1.0);
    let after = capture(&host, &mut framebuffer);
    let assert_clipped_pixels = |before: &[u8], after: &[u8], viewer: Rect| {
        let mut changed = false;
        for (index, (a, b)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
            if a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1) {
                let point = Point::new(
                    (index % size.0 as usize) as f32 + 0.5,
                    (index / size.0 as usize) as f32 + 0.5,
                );
                assert!(
                    viewer.contains(point),
                    "native overlay painted outside {viewer:?} at {point:?}"
                );
                changed = true;
            }
        }
        assert!(changed, "GPU Viewer lost the native Draw");
    };
    assert_clipped_pixels(&before, &after, viewer);

    // The widget no longer samples the old spatial texture at the new
    // display density. Draw authority must disappear on the same turn.
    assert_ne!(
        host.viewer_presentation_geometry(2.0).unwrap().presentation,
        spatial
    );
    host.update_selected_openfx_overlay(&theme, 2.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert!(!host.preview_service.has_viewer_overlay_draw());
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_some());

    let actions = PendingUiActions::default();
    actions.push(crate::app::ui_actions::viewer_set_zoom_scale_action(
        crate::app::ui_actions::ViewerSetZoomScalePayload { scale: Some(16.0) },
    ));
    host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
    let cropped = host.viewer_presentation_geometry(1.0).unwrap();
    assert_ne!(cropped.presentation, spatial);
    let source = cropped.presentation.normalized_source_rect();
    assert!(source.width < 1.0 && source.height < 1.0);
    assert_eq!(host.presented_openfx_frame(occurrence), Some(visible));
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert!(!host.preview_service.has_viewer_overlay_draw());

    host.clear_external_viewer_frame();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.presented_openfx_frame(occurrence).is_none());
    assert!(host.openfx_overlay_selection.is_none());
    assert!(framebuffer.unregister_viewer_frame(&key));
    drop(_output);

    // The Window retires the old spatial carrier before asking the same
    // Playback authority to renew the still. The replacement has its own
    // texture and must re-establish an actual native origin.
    host.renew_still_frame_demand_after_output_retirement().unwrap();
    let mut replacement = prepare_picture(&mut host);
    let key = ExternalTextureKey::new("cropped-native-overlay-gpu-texture").unwrap();
    let _output = register_picture(
        &host,
        &mut framebuffer,
        &mut replacement,
        cropped.presentation,
        key.clone(),
    );
    assert!(matches!(
        host.set_external_viewer_frame(&replacement, key.as_str(), cropped.presentation),
        FramePresentationDisposition::Presented(_)
    ));
    host.refresh_if_dirty(bounds);
    let replacement_origin = host.presented_openfx_frame(occurrence).unwrap();
    assert_eq!(replacement_origin.worker(), worker);
    let pixels = capture(&host, &mut framebuffer);
    for [u, v] in [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]] {
        let base = picture_pixel(
            &before,
            viewer,
            [source.x + source.width * u, source.y + source.height * v],
        );
        let sample = picture_pixel(&pixels, cropped.visible_rect, [u, v]);
        assert!(
            base.iter()
                .zip(sample)
                .all(|(reference, actual)| reference.abs_diff(actual) <= 1),
            "cropped sample at {u}, {v}: expected {base:?}, got {sample:?}",
        );
    }

    host.update_selected_openfx_overlay(&theme, 1.0);
    let binding = host
        .openfx_overlay_selection
        .as_ref()
        .expect("cropped texture can Draw")
        .binding
        .clone();
    assert_eq!(binding.frame, replacement_origin);
    assert_eq!(binding.texture_key, key.as_str());
    let deadline = Instant::now() + Duration::from_secs(5);
    if legacy {
        while !host.preview_service.has_viewer_overlay_draw() {
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "legacy cropped Viewer Draw did not arrive"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        host.update_selected_openfx_overlay(&theme, 1.0);
        let (presented, projection) = host.openfx_pointer_target(1.0).unwrap();
        assert_eq!(presented, binding);
        assert_eq!(projection.clip(), cropped.visible_rect);
        let upload = host.selected_openfx_overlay_raster().unwrap();
        assert_eq!(
            upload.raster.extent,
            [
                cropped.presentation.output_width,
                cropped.presentation.output_height,
            ]
        );
        assert_clipped_pixels(
            &pixels,
            &capture(&host, &mut framebuffer),
            cropped.visible_rect,
        );
        return;
    }
    let draw = loop {
        if let Some(draw) = host.preview_service.take_viewer_overlay_draw(&binding) {
            break draw;
        }
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "native cropped Viewer Draw did not arrive"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(
        draw.completion.result,
        crate::openfx_host::OverlayResult::Drawn { .. }
    ));
    let projection = draw.projection.unwrap();
    assert_eq!(projection.clip(), cropped.visible_rect);

    use crate::openfx_host::{OverlayInput, OverlayResult};
    let focus = host
        .preview_service
        .submit_viewer_overlay_input(binding.clone(), OverlayInput::GainFocus)
        .expect("admit input on the accepted frame's worker");
    host.preview_service.cancel_viewer_overlay_draw();
    let result = focus.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(
        result.result,
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    let loss = host
        .preview_service
        .submit_viewer_overlay_input(binding.clone(), OverlayInput::LoseFocus)
        .expect("admit matching focus loss");
    let result = loss.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(
        result.result,
        OverlayResult::Input {
            status: 0,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );

    use crate::app_ui::openfx_pointer::OpenFxPointer;
    use mondrian_ui_core::types::{Modifiers, MouseButton, UiEvent};
    for (fraction, claimed, cancelled) in [
        (0.25, false, false),
        (0.75, true, false),
        (0.75, false, true),
    ] {
        let point = Point::new(
            cropped.visible_rect.x + cropped.visible_rect.width * fraction,
            cropped.visible_rect.y + cropped.visible_rect.height * 0.5,
        );
        let press = UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        let release = UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        let mut pointer = OpenFxPointer::default();
        let mut submit = |binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
                          input| {
            host.submit_openfx_pointer_input(binding, input)
        };
        assert!(pointer.press(&press, binding.clone(), projection, None, &mut submit));
        if claimed {
            assert!(pointer
                .buffer(&UiEvent::MouseMove { position: point, modifiers: Modifiers::none() }));
        }
        if cancelled {
            pointer.window_blur();
            assert!(!pointer.buffer(&release));
        } else {
            assert!(
                pointer.buffer(&release),
                "hold release before asynchronous native claim"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut replay = Vec::new();
        let mut statuses = Vec::new();
        while pointer.binding().is_some() {
            let turn = pointer.poll(&mut submit);
            replay.extend(turn.replay);
            if let Some((_, result, _)) = turn.completion {
                let OverlayResult::Input { status, .. } = result.result else {
                    panic!("expected actual native input receipt: {:?}", result.result);
                };
                statuses.push(status);
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        if cancelled {
            assert!(replay.is_empty());
            assert_eq!(statuses, [14, 0]); // Focus and compensating LoseFocus
        } else if claimed {
            assert!(replay.is_empty());
            assert_eq!(statuses, [14, 0, 14, 0, 0]); // Focus, Down, Move, Up, LoseFocus
        } else {
            assert_eq!(replay.len(), 2);
            assert!(matches!(replay[0], UiEvent::MouseDown { position, .. } if position == point));
            assert!(matches!(replay[1], UiEvent::MouseUp { position, .. } if position == point));
            assert_eq!(statuses, [14, 14, 0]); // Focus, unclaimed Down, LoseFocus
        }
    }

    use crate::app_ui::openfx_pointer::DeferredPointerEvent;
    let button = |fraction: f32| {
        let position = Point::new(
            cropped.visible_rect.x + cropped.visible_rect.width * fraction,
            cropped.visible_rect.y + cropped.visible_rect.height * 0.5,
        );
        (
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        )
    };
    let (left_down, left_up) = button(0.25);
    let (right_down, right_up) = button(0.75);
    let mut pointer = OpenFxPointer::default();
    let mut submit = |binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding, input| {
        host.submit_openfx_pointer_input(binding, input)
    };
    assert!(pointer.press(&left_down, binding.clone(), projection, None, &mut submit));
    assert!(pointer.buffer(&left_up));
    assert!(matches!(
        pointer.defer_live(&right_down),
        DeferredPointerEvent::Waiting
    ));
    assert!(matches!(
        pointer.defer_live(&right_up),
        DeferredPointerEvent::Waiting
    ));
    assert!(pointer.take_ready_deferred().is_none());

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut replay = Vec::new();
    let mut statuses = Vec::new();
    loop {
        let turn = pointer.poll(&mut submit);
        replay.extend(turn.replay);
        if let Some((_, result, _)) = turn.completion {
            let OverlayResult::Input { status, .. } = result.result else {
                panic!("expected actual native input receipt: {:?}", result.result);
            };
            statuses.push(status);
        }
        if let Some(event) = pointer.take_ready_deferred() {
            if matches!(event, UiEvent::MouseDown { .. }) {
                assert_eq!(
                    replay.len(),
                    2,
                    "first click must be replayed before the next claim"
                );
                assert!(pointer.press(&event, binding.clone(), projection, None, &mut submit));
            } else {
                assert!(pointer.buffer(&event));
            }
        } else if pointer.binding().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "deferred click must settle");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(statuses, [14, 14, 0, 14, 0, 0, 0]);
    assert!(matches!((&replay[0], &left_down),
            (UiEvent::MouseDown { position, .. }, UiEvent::MouseDown { position: original, .. }) if position == original));
    assert!(matches!((&replay[1], &left_up),
            (UiEvent::MouseUp { position, .. }, UiEvent::MouseUp { position: original, .. }) if position == original));

    // The previous checks use the read-only route. Deliberately exercise
    // the app's actual edit admission and completion on the accepted frame.
    assert!(host.preview_service.submit_viewer_overlay_draw(binding.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while host.openfx_pointer_target(1.0).is_none() {
        host.update_selected_openfx_overlay(&theme, 1.0);
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "the native Draw must install a pointer target"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    host.preview_service.cancel_viewer_overlay_draw();
    let parameter_values = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        [
            "Amount",
            "Spatial Pattern",
            "Position",
            "Radius",
            "Shape",
            "Tint",
            "Offset",
            "Color",
            "Shift",
            "Direction",
            "Variant",
        ]
        .map(|label| {
            effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.display_name == label)
                .unwrap()
                .1
                .static_value()
                .clone()
        })
    };
    let before_edits = parameter_values(&host.app_state());
    assert_eq!(
        before_edits[2],
        mondrian_core::PropertyValue::DoubleVec2([16.0, 48.0])
    );
    let undo_count = |host: &AppUiHost| {
        host.app_state.borrow().authoring_history().unwrap().diagnostics().undo_entries
    };
    let before_undo = undo_count(&host);

    if live {
        let mut texture = key;
        let mut output_lease = Some(_output);
        let mut index = 0;
        let mut republish = |host: &mut AppUiHost,
                             framebuffer: &mut TestUiFramebuffer,
                             record_working_frame| {
            use crate::app::preview_execution::PreviewGpuWorkingInput;
            use mondrian_renderer::{ViewerGpuExecutionLayer, ViewerGpuSourceLayer};

            host.clear_external_viewer_frame();
            assert!(framebuffer.unregister_viewer_frame(&texture));
            drop(output_lease.take());
            // The Window can request its next frame before RedrawRequested.
            host.sync_native_visual_gui_presence();
            let registry = host.root.native_visual_gui_registry();
            let author = host.openfx_pointer_author_target().expect("current effect author view");
            assert!(registry.controller(&author.view).is_some());
            let revision = registry.revision();
            host.refresh_if_dirty(bounds);
            assert_eq!(
                registry.revision(),
                revision,
                "widget rebuild must keep the current GUI authority"
            );
            let frame = prepare_picture(host);
            assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
            let spatial = host.viewer_presentation_geometry(1.0).unwrap().presentation;
            index += 1;
            texture = ExternalTextureKey::new(format!("live-viewer-{index}")).unwrap();
            output_lease =
                Some(framebuffer.register_viewer_frame(&frame, spatial, texture.clone()));
            assert!(matches!(
                host.set_external_viewer_frame(&frame, texture.as_str(), spatial),
                FramePresentationDisposition::Presented(_)
            ));
            host.refresh_if_dirty(bounds);
            let deadline = Instant::now() + Duration::from_secs(5);
            while host.openfx_pointer_target(1.0).is_none() {
                host.update_selected_openfx_overlay(&theme, 1.0);
                host.poll_background_tasks(bounds);
                assert!(
                    Instant::now() < deadline,
                    "replacement Viewer target must arrive"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            let frame_pixels = capture(host, framebuffer);
            let display_pixel = picture_pixel(&frame_pixels, cropped.visible_rect, [0.25, 0.75]);
            let working_frame = if record_working_frame {
                let PreviewGpuWorkingInput::GpuComposite { layers } = &frame.working_input;
                let [ViewerGpuExecutionLayer::Source(source)] = layers.as_slice() else {
                    panic!("expected one working layer from the native Generator");
                };
                let ViewerGpuSourceLayer::Media { frame: Some(working), .. } = source.as_ref()
                else {
                    panic!("expected the actual Float32 frame submitted to the Viewer");
                };
                Some(working.clone())
            } else {
                None
            };
            (display_pixel, working_frame)
        };
        let initial_pixel = picture_pixel(&pixels, cropped.visible_rect, [0.25, 0.75]);
        let poll_until =
            |host: &mut AppUiHost,
             pointer: &mut OpenFxPointer,
             condition: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !condition(host, pointer) {
                    let (replay, _) = host.poll_openfx_pointer(pointer, 1.0, false);
                    assert!(replay.is_empty(), "editable right press is captured");
                    assert!(
                        Instant::now() < deadline,
                        "native live gesture did not settle"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        let directory = tempfile::tempdir().unwrap();
        let export_path = directory.path().join("viewer-gesture.exrseq");
        let test_private_sync =
            std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").as_deref() == Ok("app");
        let private_value = |state: &AppState| {
            let effect = state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .unwrap();
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path("Private State"),
            );
            effect.properties.property(&path).unwrap().static_value().clone()
        };
        let initial_private = mondrian_core::PropertyValue::Text("committed".into());
        let synced_private = mondrian_core::PropertyValue::Text("opaque-β\nline 2".into());
        if test_private_sync {
            assert_eq!(private_value(&host.app_state()), initial_private);
        }
        let mut pointer = OpenFxPointer::default();
        for cancel in [true, false] {
            let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
            assert!(pointer.press_live(
                &right_down,
                binding,
                projection,
                host.openfx_pointer_author_target(),
                &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
            ));
            poll_until(&mut host, &mut pointer, &|host, _| {
                parameter_values(&host.app_state())[0]
                    == mondrian_core::PropertyValue::Double(0.375)
            });
            {
                use mondrian_core::PropertyValue;
                let staged = parameter_values(&host.app_state());
                assert_eq!(staged[3], PropertyValue::Int(-7));
                assert_eq!(staged[4], PropertyValue::Enum("1".into()));
                assert_eq!(
                    staged[5],
                    PropertyValue::DoubleColor([0.125, 0.25, 0.375, 0.625])
                );
                assert_eq!(staged[6], PropertyValue::IntVec3([-3, 4, 5]));
                assert_eq!(staged[7], PropertyValue::DoubleRgb([0.125, 0.625, 0.25]));
                assert_eq!(staged[8], PropertyValue::IntVec2([-2, 7]));
                assert_eq!(staged[9], PropertyValue::DoubleVec3([1.125, -2.25, 3.5]));
                assert_eq!(staged[10], PropertyValue::Enum("variant.β".into()));
            }
            {
                let mut state = host.app_state.borrow_mut();
                let request = viewer_frame_export_request(&state, export_path.clone());
                let error = state.enqueue_timeline_export(request).unwrap_err();
                assert!(error.to_string().contains("OpenFX 监视器参数编辑"));
                assert!(state.export_jobs_snapshot().is_empty() && !export_path.exists());
            }
            let autosave = host.app_state.borrow_mut().write_autosave_snapshot(1, 1);
            assert!(autosave.unwrap_err().to_string().contains("provisional OpenFX Viewer edit"));
            let (down_pixel, _) = republish(&mut host, &mut framebuffer, false);
            assert!(
                down_pixel[1] > initial_pixel[1],
                "Down edits real Viewer pixels before release"
            );
            assert!(
                down_pixel[2] > initial_pixel[2],
                "the native render reads the revised Integer and Choice values"
            );
            assert!(
                down_pixel[0] > initial_pixel[0],
                "the native render reads the compound parameter edits"
            );
            let UiEvent::MouseDown { position, .. } = right_down else {
                unreachable!()
            };
            assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
            poll_until(&mut host, &mut pointer, &|host, _| {
                parameter_values(&host.app_state())[0] == mondrian_core::PropertyValue::Double(0.5)
            });
            let (move_pixel, _) = republish(&mut host, &mut framebuffer, false);
            assert!(
                move_pixel[1] > down_pixel[1],
                "Motion on the replacement updates real pixels"
            );
            if cancel {
                pointer.window_blur();
                poll_until(&mut host, &mut pointer, &|_, pointer| {
                    pointer.binding().is_none()
                });
                assert_eq!(parameter_values(&host.app_state()), before_edits);
                assert_eq!(undo_count(&host), before_undo);
                let (restored_pixel, _) = republish(&mut host, &mut framebuffer, false);
                assert!(initial_pixel[0].abs_diff(restored_pixel[0]) <= 1);
                assert!(initial_pixel[1].abs_diff(restored_pixel[1]) <= 1);
                assert!(initial_pixel[2].abs_diff(restored_pixel[2]) <= 1);
                if test_private_sync {
                    assert_eq!(private_value(&host.app_state()), initial_private);
                }
            } else {
                assert!(pointer.buffer(&right_up));
                poll_until(&mut host, &mut pointer, &|_, pointer| {
                    pointer.binding().is_none()
                });
                assert_eq!(
                    parameter_values(&host.app_state())[0],
                    mondrian_core::PropertyValue::Double(0.625)
                );
                let settled = parameter_values(&host.app_state());
                assert_eq!(settled[3], mondrian_core::PropertyValue::Int(9));
                assert_eq!(settled[4], mondrian_core::PropertyValue::Enum("1".into()));
                assert_eq!(undo_count(&host), before_undo + 1);
                assert_eq!(
                    host.app_state().authoring_history().unwrap().undo_description(),
                    Some("Move Viewer Position"),
                );
                let (display_pixel, preview) = republish(&mut host, &mut framebuffer, true);
                let preview = preview.expect("published working frame");
                let pixels = &preview.rgba_f32().data;
                assert!(
                        pixels.iter().all(|pixel| *pixel == [0.25, 0.625, 0.5, 1.0]),
                        "settled working sample {:?}, Viewer pixel {display_pixel:?}, Motion pixel {move_pixel:?}",
                        pixels.first()
                    );
                let mut state = host.app_state.borrow_mut();
                if test_private_sync {
                    assert_eq!(private_value(&state), synced_private);
                    let archive = directory.path().join("private-viewer.mdp");
                    state.save_project_file_as(archive.clone()).unwrap();
                    let mut reopened = AppState::new();
                    reopened.open_project_file(archive).unwrap();
                    assert_eq!(private_value(&reopened), synced_private);
                    reopened.close_project().unwrap();
                }

                let request = viewer_frame_export_request(&state, export_path.clone());
                let job = state.enqueue_timeline_export(request).unwrap();
                // Undo after admission. The queued delivery owns the
                // settled snapshot and must still publish the edited frame.
                assert!(state.undo_timeline().unwrap());
                assert_eq!(parameter_values(&state), before_edits);
                if test_private_sync {
                    assert_eq!(private_value(&state), initial_private);
                    assert!(state.redo_timeline().unwrap());
                    assert_eq!(private_value(&state), synced_private);
                    assert!(state.undo_timeline().unwrap());
                }
                assert_viewer_export_pixels(
                    &mut state,
                    job,
                    &export_path,
                    &preview.rgba_f32().data,
                );
            }
        }
        host.clear_external_viewer_frame();
        assert!(framebuffer.unregister_viewer_frame(&texture));
        drop(output_lease);
        return;
    }

    let draft_position = |host: &mut AppUiHost, binding: &_| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(draw) = host.preview_service.take_viewer_overlay_draw(binding) {
                let OverlayResult::Drawn { commands, .. } = draw.completion.result else {
                    panic!("expected native Draw: {:?}", draw.completion.result);
                };
                return commands
                    .iter()
                    .find(|command| command.text.as_deref() == Some("draft"))
                    .map(|command| command.points[0]);
            }
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "native draft Draw did not arrive"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    let stale_target = host.openfx_pointer_author_target().expect("current editable owner");
    let mut completed_edits = Vec::new();
    for (down, up, should_commit, cancel) in [
        (&left_down, &left_up, false, false),
        (&right_down, &right_up, false, true),
        (&right_down, &right_up, true, false),
    ] {
        let target = host.openfx_pointer_author_target().expect("current editable owner");
        let mut pointer = OpenFxPointer::default();
        assert!(pointer.press(
            down,
            binding.clone(),
            projection,
            Some(target),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input)
        ));
        if should_commit {
            let UiEvent::MouseDown { position, .. } = *down else {
                unreachable!()
            };
            assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        }
        if !cancel {
            assert!(pointer.buffer(up));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_drafts = 0;
        let mut committed = false;
        let mut observed_claim = false;
        while pointer.binding().is_some() {
            let turn = pointer
                .poll(&mut |binding, input| host.submit_openfx_pointer_input(binding, input));
            if let Some((binding, completion, author)) = turn.completion {
                if let OverlayResult::Input { ref edits, status, redraw, .. } = completion.result {
                    if status == 0 && redraw {
                        observed_claim = true;
                    }
                    if should_commit && !edits.is_empty() {
                        assert!(author.is_some());
                        assert_eq!(edits.len(), 11);
                        completed_edits = edits.clone();
                        assert_eq!(parameter_values(&host.app_state()), before_edits);
                        committed = true;
                    }
                }
                if cancel && matches!(completion.result, OverlayResult::Input { redraw: true, .. })
                {
                    assert!(host.finish_openfx_pointer_input(binding.clone(), completion, author));
                    let expected = [Some([11.25, -2.5]), Some([14.5, -3.25]), None];
                    assert_eq!(
                        draft_position(&mut host, &binding),
                        expected[observed_drafts]
                    );
                    assert_eq!(parameter_values(&host.app_state()), before_edits);
                    observed_drafts += 1;
                    if observed_drafts == 1 {
                        let UiEvent::MouseDown { position, .. } = *down else {
                            unreachable!()
                        };
                        assert!(pointer.buffer(&UiEvent::MouseMove {
                            position,
                            modifiers: Modifiers::none()
                        }));
                    } else if observed_drafts == 2 {
                        pointer.window_blur();
                    }
                } else if committed && author.is_some() {
                    assert!(host.finish_openfx_pointer_input(binding, completion, author));
                }
            }
            assert!(
                Instant::now() < deadline,
                "editable pointer gesture must settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(observed_claim, should_commit || cancel);
        assert_eq!(committed, should_commit);
        assert_eq!(observed_drafts, if cancel { 3 } else { 0 });
        assert_eq!(undo_count(&host), before_undo + usize::from(should_commit));
        if !should_commit {
            assert_eq!(parameter_values(&host.app_state()), before_edits);
        }
    }
    assert_eq!(
        parameter_values(&host.app_state()),
        [
            mondrian_core::PropertyValue::Double(0.625),
            mondrian_core::PropertyValue::Bool(false),
            mondrian_core::PropertyValue::DoubleVec2([37.25, -8.5]),
            mondrian_core::PropertyValue::Int(9),
            mondrian_core::PropertyValue::Enum("1".into()),
            mondrian_core::PropertyValue::DoubleColor([0.25, 0.375, 0.625, 0.75]),
            mondrian_core::PropertyValue::IntVec3([-7, 8, 9]),
            mondrian_core::PropertyValue::DoubleRgb([0.75, 0.375, 0.5]),
            mondrian_core::PropertyValue::IntVec2([9, -5]),
            mondrian_core::PropertyValue::DoubleVec3([-3.75, 2.125, 1.5]),
            mondrian_core::PropertyValue::Enum("variant.final".into()),
        ]
    );
    let edited = parameter_values(&host.app_state());
    assert!(host.app_state.borrow_mut().undo_timeline().unwrap());
    assert_eq!(parameter_values(&host.app_state()), before_edits);
    assert_eq!(undo_count(&host), before_undo);
    assert!(!host.commit_openfx_pointer_edits(stale_target, completed_edits).unwrap());
    assert_eq!(parameter_values(&host.app_state()), before_edits);
    assert_eq!(undo_count(&host), before_undo);
    assert!(host.app_state.borrow_mut().redo_timeline().unwrap());
    assert_eq!(parameter_values(&host.app_state()), edited);
    let directory = tempfile::tempdir().expect("OpenFX project archive");
    let path = directory.path().join("Viewer Position.mdp");
    host.app_state
        .borrow_mut()
        .save_project_file_as(path.clone())
        .expect("save Viewer edit");
    let mut reopened = AppState::new();
    reopened.open_project_file(path).expect("reopen Viewer edit");
    assert_eq!(parameter_values(&reopened), edited);
    assert!(!reopened.can_undo_action());

    host.clear_external_viewer_frame();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(framebuffer.unregister_viewer_frame(&key));
}

fn native_choice_project(
    extent: u32,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    native_filter_project(extent, &binary)
}

fn native_filter_project(
    extent: u32,
    binary: &std::path::Path,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    native_filter_project_with_identifier(extent, binary, None)
}

fn native_filter_project_with_identifier(
    extent: u32,
    binary: &std::path::Path,
    identifier: Option<&str>,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::register_selected_openfx_filter;
    use mondrian_core::SampleAspectRatio;
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let inspection = inspect_openfx_binary(&product, binary).expect("native effect inspection");
    let kind = register_selected_openfx_filter(
        &product,
        &inspection,
        identifier.unwrap_or_else(|| inspection.plugins[0].identifier.as_str()),
    )
    .expect("register native Filter");
    let geometry =
        mondrian_effects::EffectProjectGeometry::new(extent, extent, SampleAspectRatio::SQUARE)
            .unwrap();
    let effect = mondrian_effects::instantiate_effect_node_with_project_geometry(kind, geometry)
        .expect("effect instance");
    let effect_id = effect.id;
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(extent, extent);
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    clip.is_disabled = false;
    clip.add_effect_node(effect);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    (state, clip_id, effect_id)
}

#[test]
#[ignore = "requires the unmodified official Custom bundle and a rebuilt product"]
fn official_custom_inspector_keys_share_the_project_undo_and_archive() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::AnimationChannelValue;
    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "official_custom_inspector_keys_share_the_project_undo_and_archive",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let read = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("data"),
        );
        let property = effect.properties.property(&path).unwrap();
        assert!(property.descriptor.schema.is_animatable);
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("official Custom data must stay opaque Bytes");
                };
                (key.id, key.time, value.clone())
            })
            .collect::<Vec<_>>()
    };
    let clip_time = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.timeline_to_clip_time(state.current_timeline_time().unwrap().unwrap())
            .unwrap()
    };
    let payload_index = |value: &mondrian_core::ParameterBytes| {
        let [version, index] = value.as_slice().as_chunks::<4>().0 else {
            panic!("official Custom MyData must contain two native integers");
        };
        assert_eq!(value.as_slice().len(), 8);
        assert_eq!(i32::from_ne_bytes(*version), 1);
        i32::from_ne_bytes(*index)
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let first_owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(read(&host.app_state()).is_empty());
    let time = clip_time(&host.app_state());
    let press = |host: &mut AppUiHost| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: "button".to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
        assert_eq!(native_choice_picture(host, bounds, effect_id), initial);
    };

    press(&mut host);
    let first = read(&host.app_state());
    assert_eq!(first.len(), 1, "{:?}", host.app_state().status_hint());
    assert_eq!(first[0].1, time);
    assert_eq!(payload_index(&first[0].2), 1);
    assert!(
        first_owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
    );

    press(&mut host);
    let updated = read(&host.app_state());
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].0, first[0].0);
    assert_eq!(payload_index(&updated[0].2), 2);
    assert!(
        first_owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
    );

    host.app_state.borrow_mut().seek(7).unwrap();
    host.refresh_window_preview_state();
    native_choice_picture(&mut host, bounds, effect_id);
    let later = clip_time(&host.app_state());
    press(&mut host);
    let saved = read(&host.app_state());
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0], updated[0]);
    assert_eq!(saved[1].1, later);
    assert_eq!(payload_index(&saved[1].2), 3);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), updated);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), saved);

    let project = dir.path().join("custom-keys.mdp");
    host.dispatch_editor_action(Action::SaveProjectAs(project.clone())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while host.app_state().current_project_path() != Some(project.as_path()) {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "{:?}",
            host.app_state().status_hint()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.open_project_file(project).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read(&reopened), saved);
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
}

#[test]
#[ignore = "requires ViewerOverlayProbe with MONDRIAN_PARAMETRIC_BACKGROUND_PROBE and matching Product"]
fn native_parametric_background_is_painted_only_for_the_current_inspector_view() {
    use mondrian_ui_renderer::{DrawCommand, DrawEncoder};
    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_parametric_background_is_painted_only_for_the_current_inspector_view",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    assert!(std::env::var_os("MONDRIAN_OPENFX_VIEWER_BACKGROUND_INSPECTOR").is_some());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1440.0, 1600.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("background.toml"), bounds);
    native_choice_picture(&mut host, bounds, effect_id);
    let theme = mondrian_ui_theme::current_theme();
    let paint = |host: &mut AppUiHost, scale| {
        host.update_parametric_backgrounds(bounds, scale);
        let mut encoder = DrawEncoder::new();
        TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, scale);
        encoder.finish_scaled(scale).into_iter().find_map(|command| match command {
            DrawCommand::RasterImage { key, width, height, rgba, .. }
                if key.starts_with("openfx-parametric-background-") =>
            {
                Some((key, width, height, rgba))
            }
            _ => None,
        })
    };
    let wait = |host: &mut AppUiHost, scale| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            host.poll_background_tasks(bounds);
            if let Some(image) = paint(host, scale) {
                return image;
            }
            assert!(
                Instant::now() < deadline,
                "Inspector did not paint the native curve background"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let (first, width, height, rgba) = wait(&mut host, 1.0);
    assert!(rgba.chunks_exact(4).any(|pixel| pixel == [128, 0, 192, 255]));
    assert!(
        paint(&mut host, 1.5).is_none(),
        "the previous density must not paint"
    );
    assert!(
        paint(&mut host, 2.0).is_none(),
        "the previous density must not paint"
    );
    let (second, new_width, new_height, rgba) = wait(&mut host, 2.0);
    assert_ne!(first, second);
    assert!(new_width > width && new_height > height);
    assert!(rgba.chunks_exact(4).any(|pixel| pixel == [128, 0, 192, 255]));
}

#[test]
#[ignore = "requires native ViewerOverlayProbe in Parametric mode and matching Product"]
fn native_viewer_parametric_gesture_replays_exact_curves_and_settles_once() {
    use crate::app_ui::openfx_pointer::OpenFxPointer;
    use mondrian_core::PropertyValue;

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_viewer_parametric_gesture_replays_exact_curves_and_settles_once",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    // Worker and authoring diagnostics are needed if a native reply is late or rejected.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init()
        .expect("the isolated qualification child has no tracing subscriber");
    assert!(std::env::var_os("MONDRIAN_OPENFX_VIEWER_PARAMETRIC").is_some());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Transfer"),
    );
    let author_time = state
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .timeline_to_clip_time(state.current_timeline_time().unwrap().unwrap())
        .unwrap();
    let key_id = if std::env::var_os("MONDRIAN_OPENFX_VIEWER_PARAMETRIC_TIMED").is_some() {
        use mondrian_core::automation::{InterpolationType, Keyframe};
        let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
        let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
        let mut property = effect.properties.property(&path).unwrap().clone();
        let key = Keyframe::from_preset(
            author_time,
            property.static_value().clone(),
            InterpolationType::Hold,
        );
        let id = key.id;
        property.set_exact_keyframe(key).unwrap();
        effect.properties.upsert(property);
        Some(id)
    } else {
        None
    };
    let curves = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let property = effect.properties.property(&path).unwrap();
        if let Some(id) = key_id {
            assert_eq!(property.keyframe_at(author_time).unwrap().id, id);
        }
        match property.evaluate(author_time) {
            PropertyValue::ParametricCurves(curves) => curves,
            value => panic!("Viewer edit changed the curve type to {value:?}"),
        }
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before = curves(&state);
    let undo_before = history(&state);
    let authored = |value| {
        use mondrian_core::automation::ParametricPointEdit;
        let from = before.channels()[0][1];
        before
            .edit_point(
                0,
                ParametricPointEdit::Move {
                    from,
                    to: mondrian_core::ParametricPoint { y: value, ..from },
                },
            )
            .unwrap()
    };
    let pressed = authored(0.375_f64.next_up());
    let dragged = authored(0.5);
    let released = authored(0.625);
    let trace = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    let no_op_actions = || {
        std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter(|line| *line == "curve-noop")
            .count()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let theme = mondrian_ui_theme::current_theme();
    let mut host = native_choice_host(state, dir.path().join("parametric-viewer.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let mut pointer = OpenFxPointer::default();
    let poll_until = |host: &mut AppUiHost,
                      pointer: &mut OpenFxPointer,
                      phase: &str,
                      ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            host.poll_background_tasks(bounds);
            let (replayed, _) = host.poll_openfx_pointer(pointer, 1.0, false);
            assert!(
                replayed.is_empty(),
                "the native curve Interact should claim the press"
            );
            assert!(
                Instant::now() < deadline,
                "native curve gesture did not settle during {phase}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    for cancel in [true, false] {
        poll_until(&mut host, &mut pointer, "target", &|host, _| {
            host.openfx_pointer_target(1.0).is_some()
        });
        let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
        let owner = binding.frame.origin();
        let rect = projection.clip();
        let position = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let press = UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert!(pointer.press_live(
            &press,
            binding,
            projection,
            host.openfx_pointer_author_target(),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
        ));
        poll_until(&mut host, &mut pointer, "press", &|host, _| {
            curves(&host.app_state()) == pressed
        });
        let pressed_green = native_choice_picture(&mut host, bounds, effect_id)[1];
        assert!(pressed_green < initial[1]);
        let gesture = host.app_state().native_viewer_parameter_gesture().unwrap();
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        let previous_no_ops = no_op_actions();
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, "net-zero motion", &|_, _| {
            no_op_actions() > previous_no_ops
        });
        assert_eq!(curves(&host.app_state()), pressed);

        // A Draw may retire independently of the bound frame. Only the
        // original gesture may finish applying its in-flight Pen reply.
        host.openfx_overlay_selection.as_mut().unwrap().projection = None;
        let (replayed, _) = host.poll_openfx_pointer(&mut pointer, 1.0, false);
        assert!(replayed.is_empty());
        assert!(!pointer.is_cancelled());
        assert_eq!(
            host.app_state().native_viewer_parameter_gesture(),
            Some(gesture)
        );

        let position = Point::new(position.x + 4.0, position.y);
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, "drag", &|host, _| {
            curves(&host.app_state()) == dragged
        });
        let dragged_green = native_choice_picture(&mut host, bounds, effect_id)[1];
        assert!(pressed_green < dragged_green && dragged_green < initial[1]);
        assert_eq!(
            host.app_state().native_viewer_parameter_gesture(),
            Some(gesture)
        );
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        if cancel {
            pointer.window_blur();
        } else {
            assert!(pointer.buffer(&UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }));
        }
        poll_until(&mut host, &mut pointer, "settlement", &|_, pointer| {
            pointer.binding().is_none()
        });
        assert!(host.app_state().native_viewer_parameter_gesture().is_none());
        if cancel {
            assert_eq!(curves(&host.app_state()), before);
            assert_eq!(history(&host.app_state()), undo_before);
            assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        } else {
            assert_eq!(curves(&host.app_state()), released);
            assert_eq!(history(&host.app_state()), undo_before + 1);
            assert_eq!(
                host.app_state().authoring_history().unwrap().undo_description(),
                Some("Edit transfer curve")
            );
            let released_green = native_choice_picture(&mut host, bounds, effect_id)[1];
            assert!(dragged_green < released_green && released_green < initial[1]);
            assert!(owner
                .same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
        }
    }
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(curves(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(curves(&host.app_state()), released);
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_viewer_bytes_keys_follow_one_reversible_gesture() {
    use crate::app_ui::openfx_pointer::OpenFxPointer;
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_viewer_bytes_keys_follow_one_reversible_gesture",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let on = ParameterBytes::new(vec![1]).unwrap();
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &[0.0, 2.0, 9.0].map(|frame| OpenFxKeyEdit::BytesKey {
                name: "payload".into(),
                frame,
                value: Some(empty.clone()),
            }),
            "Seed a held curve",
        )
        .unwrap();

    let inspect = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = |name| {
            effect
                .properties
                .property(&mondrian_core::effect_data::namespaced_effect_path(
                    effect_id,
                    &crate::openfx_effect::openfx_parameter_path(name),
                ))
                .unwrap()
        };
        let keys = property("payload").channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Viewer edit changed the Bytes type");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.clone(),
                )
            })
            .collect::<Vec<_>>();
        (keys, property("empty").static_value().clone())
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before = inspect(&state);
    let undo_before = history(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let theme = mondrian_ui_theme::current_theme();
    let mut host = native_choice_host(state, dir.path().join("bytes-viewer.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let mut pointer = OpenFxPointer::default();
    let poll_until = |host: &mut AppUiHost,
                      pointer: &mut OpenFxPointer,
                      ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            host.poll_background_tasks(bounds);
            let (replayed, _) = host.poll_openfx_pointer(pointer, 1.0, false);
            assert!(
                replayed.is_empty(),
                "the native Interact should claim this press"
            );
            assert!(
                Instant::now() < deadline,
                "native Bytes gesture did not reach its next state"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut committed = None;
    for cancel in [true, false] {
        poll_until(&mut host, &mut pointer, &|host, _| {
            host.openfx_pointer_target(1.0).is_some()
        });
        let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
        let owner = binding.frame.origin();
        let rect = projection.clip();
        let position = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let press = UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert!(pointer.press_live(
            &press,
            binding,
            projection,
            host.openfx_pointer_author_target(),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
        ));

        poll_until(&mut host, &mut pointer, &|host, _| {
            inspect(&host.app_state()).0.len() == 5
        });
        let (down, static_value) = inspect(&host.app_state());
        assert_eq!(down[2].1, 4.0);
        assert_eq!(down[2].2, on);
        assert_eq!(down[3].1, 6.0);
        assert_eq!(down[3].2, empty);
        assert_eq!(static_value, before.1);
        assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, &|host, _| {
            inspect(&host.app_state()).0[2].2 == empty
        });
        assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        if cancel {
            pointer.window_blur();
        } else {
            assert!(pointer.buffer(&UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }));
        }
        poll_until(&mut host, &mut pointer, &|_, pointer| {
            pointer.binding().is_none()
        });
        let settled = inspect(&host.app_state());
        if cancel {
            assert_eq!(settled, before);
            assert_eq!(history(&host.app_state()), undo_before);
            assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        } else {
            assert_eq!(settled.0[2], down[2]);
            assert_eq!(settled.0[3], (down[3].0, 6.0, on.clone()));
            assert_eq!(settled.1, PropertyValue::Bytes(on.clone()));
            assert_eq!(history(&host.app_state()), undo_before + 1);
            assert_eq!(
                host.app_state().authoring_history().unwrap().undo_description(),
                Some("Paint Bytes keys")
            );
            assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
            assert!(owner
                .same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
            committed = Some(settled);
        }
    }
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(inspect(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(inspect(&host.app_state()), committed.unwrap());
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_bytes_delete_exact_keys_and_keep_the_action_frame_value() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_bytes_delete_exact_keys_and_keep_the_action_frame_value",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let on = ParameterBytes::new(vec![1]).unwrap();
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &[0.0, 2.0, 4.0, 6.0, 9.0].map(|frame| OpenFxKeyEdit::BytesKey {
                name: "payload".into(),
                frame,
                value: Some(if frame == 4.0 {
                    on.clone()
                } else {
                    empty.clone()
                }),
            }),
            "Seed a held curve",
        )
        .unwrap();
    let snapshot = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("payload"),
        );
        let property = effect.properties.property(&path).unwrap();
        (
            property.channels()[0].keyframes().to_vec(),
            property.static_value().clone(),
        )
    };
    let before = snapshot(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("bytes-delete.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
    };
    press(&mut host, "delete-later-keys");
    let trimmed = snapshot(&host.app_state());
    assert_eq!(trimmed.0, before.0[..3]);
    assert_eq!(trimmed.1, before.1);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "delete-remaining-keys");
    let collapsed = snapshot(&host.app_state());
    assert!(collapsed.0.is_empty());
    assert_eq!(collapsed.1, PropertyValue::Bytes(on));
    assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), trimmed);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host.app_state()), collapsed);
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_bytes_curve_replacement_preserves_source_and_project_history() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_bytes_curve_replacement_preserves_source_and_project_history",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let bytes = |value: u8| ParameterBytes::new(vec![value]).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let seed = [
        OpenFxKeyEdit::BytesReplace {
            name: "payload".into(),
            base: empty.clone(),
            keys: [0.0, 2.0, 4.0, 6.0, 9.0]
                .into_iter()
                .map(|time| (time, empty.clone()))
                .collect(),
        },
        OpenFxKeyEdit::BytesReplace {
            name: "peer".into(),
            base: empty.clone(),
            keys: (1..=72).map(|frame| (f64::from(frame), bytes(frame))).collect(),
        },
    ];
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &seed,
            "Seed source and destination curves",
        )
        .unwrap();
    let snapshot = |state: &AppState, name: &str| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        let property = effect.properties.property(&path).unwrap();
        let keys = property
            .channels()
            .first()
            .into_iter()
            .flat_map(|channel| channel.keyframes())
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Bytes curve lost its type");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.clone(),
                )
            })
            .collect::<Vec<_>>();
        (keys, property.static_value().clone())
    };
    let original = snapshot(&state, "payload");
    let source = snapshot(&state, "peer");
    let original_static = snapshot(&state, "empty");
    let before_undo = state.authoring_history().unwrap().diagnostics().undo_entries;
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("bytes-replace.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
        let picture = native_choice_picture(host, bounds, effect_id);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        picture
    };
    assert_ne!(press(&mut host, "copy-bytes-range"), initial);
    let ranged = snapshot(&host.app_state(), "payload");
    assert_eq!(
        ranged
            .0
            .iter()
            .map(|(_, frame, value)| (*frame, value.clone()))
            .collect::<Vec<_>>(),
        vec![(1.0, bytes(2)), (2.0, bytes(3)), (3.0, bytes(4))]
    );
    assert_eq!(ranged.1, PropertyValue::Bytes(bytes(4)));
    assert_eq!(snapshot(&host.app_state(), "peer"), source);

    press(&mut host, "copy-bytes-self");
    let shifted = snapshot(&host.app_state(), "peer");
    assert_eq!(shifted.0.len(), source.0.len());
    for ((_, frame, value), (_, original_frame, old_value)) in shifted.0.iter().zip(&source.0) {
        assert_eq!(*frame, original_frame + 0.5);
        assert_eq!(
            value,
            &if *original_frame == 2.0 {
                bytes(17)
            } else {
                old_value.clone()
            }
        );
    }
    assert_eq!(snapshot(&host.app_state(), "payload"), ranged);

    press(&mut host, "clear-bytes");
    let cleared = snapshot(&host.app_state(), "payload");
    assert!(cleared.0.is_empty());
    assert_eq!(cleared.1, PropertyValue::Bytes(bytes(4)));
    assert_eq!(snapshot(&host.app_state(), "empty"), cleared);
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        before_undo + 3
    );

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "payload"), ranged);
    assert_eq!(snapshot(&host.app_state(), "empty"), original_static);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "peer"), source);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "payload"), original);
    for _ in 0..3 {
        host.dispatch_editor_action(Action::Redo).unwrap();
    }
    assert_eq!(snapshot(&host.app_state(), "payload"), cleared);
    assert_eq!(snapshot(&host.app_state(), "empty"), cleared);
    assert_eq!(snapshot(&host.app_state(), "peer"), shifted);
}

#[test]
#[ignore = "requires the native CustomCurveProbe and rebuilt Product"]
fn native_custom_curve_uses_plugin_interpolation_in_preview_and_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_export::preset::TimelineExportRange;

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_custom_curve_uses_plugin_interpolation_in_preview_and_export",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom-curve.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    host.dispatch_editor_action(
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "plant-keys".to_owned(),
            },
        ))
        .into_external_action(),
    )
    .unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    settle_openfx_inspector_button(&mut host, bounds);
    let read = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("curve"),
        );
        let property = effect.properties.property(&path).unwrap();
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                use mondrian_core::automation::AnimationChannelValue;
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Custom key did not retain its encoded payload");
                };
                (
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.as_slice().to_vec(),
                )
            })
            .collect::<Vec<_>>()
    };
    let keys = read(&host.app_state());
    assert_eq!(keys, vec![(0.0, b"0".to_vec()), (4.0, b"1".to_vec())]);
    let middle = native_choice_picture(&mut host, bounds, effect_id);
    assert!(middle[0] > initial[0]);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert!(read(&host.app_state()).is_empty());
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), keys);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), middle);

    let output = dir.path().join("custom-curve.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 6 };
    let job = state.enqueue_timeline_export(request).unwrap();
    let evaluate = |frame: f32| (frame / 4.0).clamp(0.0, 1.0).powi(2);
    let frames = (0..6)
        .map(|frame| {
            let time = frame as f32;
            vec![[evaluate(time), evaluate(time + 0.5), 0.0, 1.0]; (extent * extent) as usize]
        })
        .collect::<Vec<_>>();
    let frames = frames.iter().map(Vec::as_slice).collect::<Vec<_>>();
    assert_viewer_export_frames(&mut state, job, &output, &frames);
}

#[test]
#[ignore = "requires the native CustomCurveProbe and rebuilt Product"]
fn native_custom_copy_preserves_value_keys_and_transaction() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::openfx::",
        "native_custom_copy_preserves_value_keys_and_transaction",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom-copy.toml"), bounds);
    let snapshot = |host: &AppUiHost| {
        let state = host.app_state();
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = |name| {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            effect.properties.property(&path).unwrap()
        };
        let curve = property("curve");
        let keys = curve.channels()[0].keyframes().to_vec();
        (
            property("constant").static_value().clone(),
            curve.static_value().clone(),
            keys,
        )
    };
    let history =
        |host: &AppUiHost| host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    let press = |host: &mut AppUiHost, name: &str| {
        // A completed command may invalidate presentation before its new frame arrives.
        native_choice_picture(host, bounds, effect_id);
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
    };
    press(&mut host, "plant-keys");
    let seeded = snapshot(&host);
    assert_eq!(seeded.2.len(), 2);
    let planted_history = history(&host);
    let planted_pixels = native_choice_picture(&mut host, bounds, effect_id);

    press(&mut host, "copy-empty-range");
    let copied = snapshot(&host);
    assert_eq!(copied.0, PropertyValue::Text("0.25".into()));
    assert_eq!((&copied.1, &copied.2), (&seeded.1, &seeded.2));
    assert_eq!(history(&host), planted_history + 1);

    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    let before_refusal = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    press(&mut host, "refuse-present-key");
    assert!(host.app_state().status_hint().is_some_and(|(_, error)| *error));
    assert_eq!(snapshot(&host), copied);
    assert_eq!(history(&host), planted_history + 1);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    let recovered = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(!before_refusal.same_instance(recovered));

    press(&mut host, "copy-static");
    let replaced = snapshot(&host);
    assert_eq!(replaced.0, PropertyValue::Text("0.75".into()));
    assert_eq!(
        replaced.1,
        PropertyValue::Bytes(ParameterBytes::new(b"0.75".to_vec()).unwrap())
    );
    assert!(replaced.2.is_empty());
    assert_eq!(history(&host), planted_history + 2);
    let replaced_pixels = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(replaced_pixels, planted_pixels);

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host), copied);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host), seeded);
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host), replaced);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        replaced_pixels
    );
}

fn settle_openfx_inspector_button(host: &mut AppUiHost, bounds: Rect) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while host.pending_openfx_state_command.is_some() {
        host.poll_background_tasks(bounds);
        assert!(Instant::now() < deadline, "Inspector button did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires native Parametric write probe and matching Product"]
fn native_parametric_button_keys_are_atomic_and_reopen() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_export::preset::TimelineExportRange;
    const TEST: &str =
        "app_ui::host::tests::openfx::native_parametric_button_keys_are_atomic_and_reopen";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PARAMETRIC_WRITE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    let read = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("curve"),
        );
        let property = effect.properties.property(&path).unwrap();
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::ParametricCurves(curves) = &key.value else {
                    panic!("native keys must retain their complete typed shape");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    curves.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    state.seek(4).unwrap();
    let mut host = native_choice_host(state, dir.path().join("writeback.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    assert!(read(&host.app_state()).is_empty());

    press(&mut host, "plant-keys");
    let stale = host.pending_openfx_state_command.take().unwrap();
    let proposal = stale.reply.recv_timeout(Duration::from_secs(3)).unwrap().unwrap().unwrap();
    assert_eq!(proposal.edits.len(), 2);
    host.app_state.borrow_mut().seek(5).unwrap();
    assert!(host
        .finish_openfx_state_command(stale, Ok(Some(proposal)))
        .unwrap_err()
        .to_string()
        .contains("action author changed"));
    assert!(read(&host.app_state()).is_empty());
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();

    press(&mut host, "plant-keys");
    settle_openfx_inspector_button(&mut host, bounds);
    let planted = read(&host.app_state());
    assert_eq!(
        planted.iter().map(|entry| entry.1).collect::<Vec<_>>(),
        [1.5, 4.5]
    );
    assert_eq!(planted[0].2.channels()[0].last().unwrap().y, 1.0);
    assert_eq!(planted[1].2.channels()[0].last().unwrap().y, 0.5);
    let first_edit = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(initial, first_edit);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "replace-key");
    settle_openfx_inspector_button(&mut host, bounds);
    let replaced = read(&host.app_state());
    assert_eq!(replaced.len(), 2);
    assert_eq!(replaced[0], planted[0]);
    assert_eq!(replaced[1].0, planted[1].0);
    assert_eq!(replaced[1].2.channels()[0].last().unwrap().y, 0.625);
    let second_edit = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(second_edit, first_edit);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "reject-key");
    let failed = host.pending_openfx_state_command.take().unwrap();
    let reply = failed.reply.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(reply.is_err());
    assert!(host.finish_openfx_state_command(failed, reply).is_err());
    assert_eq!(read(&host.app_state()), replaced);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), planted);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert!(read(&host.app_state()).is_empty());
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), replaced);

    let archive = dir.path().join("parametric.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(archive).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read(&reopened), replaced);
    reopened.seek(5).unwrap();
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        second_edit
    );

    let output = dir.path().join("parametric.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 4, end_frame_exclusive: 6 };
    let job = state.enqueue_timeline_export(request).unwrap();
    let pixels = (extent * extent) as usize;
    let before = vec![[1.0, 0.625, 0.0, 1.0]; pixels];
    let after = vec![[0.625, 0.625, 0.0, 1.0]; pixels];
    assert_viewer_export_frames(&mut state, job, &output, &[&before, &after]);
}

#[test]
#[ignore = "requires native Parametric write probe and matching Product"]
fn native_parametric_copy_and_delete_share_the_author_timeline() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::{AnimationChannelValue, InterpolationType, Keyframe};
    use mondrian_core::{ParametricCurves, ParametricPoint, PropertyValue, TimeScale};
    const TEST: &str =
        "app_ui::host::tests::openfx::native_parametric_copy_and_delete_share_the_author_timeline";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PARAMETRIC_WRITE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    // A dormant exact copy is still a different author state. The native
    // replacement must activate its timeline even when all shapes match.
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let copy_time = TimelineTime::from_frame_position(FramePosition::new(11, sequence.time_base()))
        .unwrap()
        .checked_scale(TimeScale::new(1, 2).unwrap())
        .unwrap();
    let effect = &mut sequence.find_clip_mut(clip_id).unwrap().effects[0];
    let target_path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("target"),
    );
    let mut dormant = effect.properties.property(&target_path).unwrap().clone();
    let domain = [2.0, 3.0];
    let dormant_base = ParametricCurves::new(
        domain,
        vec![vec![
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 1.0, y: 1.0 },
        ]],
    )
    .unwrap();
    dormant.set_static_value(PropertyValue::ParametricCurves(dormant_base)).unwrap();
    let curves = ParametricCurves::new(
        domain,
        vec![vec![
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 0.5, y: 0.25 },
            ParametricPoint { x: 1.0, y: 0.5 },
        ]],
    )
    .unwrap();
    dormant
        .set_exact_keyframe(Keyframe::from_preset(
            copy_time,
            PropertyValue::ParametricCurves(curves),
            InterpolationType::Hold,
        ))
        .unwrap();
    dormant.set_animation_enabled(false);
    effect.properties.upsert(dormant);
    let property = |state: &AppState, name| {
        let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        effect.properties.property(&path).unwrap().clone()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("copy-delete.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let submit = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
    };
    let press = |host: &mut AppUiHost, name: &str| {
        let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
        submit(host, name);
        settle_openfx_inspector_button(host, bounds);
        let preview = native_choice_picture(host, bounds, effect_id);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        preview
    };

    assert_eq!(press(&mut host, "plant-keys"), initial);
    let source = property(&host.app_state(), "curve");
    let [earlier, later] = source.channels()[0].keyframes() else {
        panic!("two authored keys")
    };
    assert_eq!(press(&mut host, "copy-keys"), initial);
    let mirror = property(&host.app_state(), "target");
    assert!(
        mirror.is_enabled(),
        "copy must enable the previously dormant target"
    );
    let [copied] = mirror.channels()[0].keyframes() else {
        panic!("one ranged copy")
    };
    let rate = host.app_state().active_sequence().unwrap().settings.frame_rate;
    assert_eq!(copied.time.to_frame_coordinate(rate).unwrap(), 5.5);
    let (
        AnimationChannelValue::ParametricCurves(copy),
        AnimationChannelValue::ParametricCurves(original),
    ) = (&copied.value, &later.value)
    else {
        panic!("typed Parametric keys")
    };
    assert_ne!(copy.domain(), original.domain());
    assert_eq!(copy.domain(), domain);
    assert_eq!(copy.channels(), original.channels());
    assert_eq!(property(&host.app_state(), "curve"), source);

    let active_keys = |state: &mondrian_core::AnimatedProperty| {
        state.channels()[0]
            .keyframes()
            .iter()
            .map(|key| (key.id, key.time))
            .collect::<Vec<_>>()
    };
    let topology = active_keys(&source);
    submit(&mut host, "reject-point-delete");
    let failed = host.pending_openfx_state_command.take().unwrap();
    let reply = failed.reply.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(reply.is_err());
    assert!(host.finish_openfx_state_command(failed, reply).is_err());
    assert_eq!(property(&host.app_state(), "curve"), source);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);

    press(&mut host, "delete-point");
    let edited = property(&host.app_state(), "curve");
    assert_eq!(active_keys(&edited), topology);
    let PropertyValue::ParametricCurves(base) = edited.static_value() else {
        panic!("curve base")
    };
    assert_eq!(base.channels()[0], [ParametricPoint { x: 0.0, y: 0.0 }]);
    let AnimationChannelValue::ParametricCurves(latest) =
        &edited.channels()[0].keyframes()[1].value
    else {
        panic!("curve key")
    };
    assert_eq!(
        latest.channels()[0],
        [
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 1.0, y: 0.5 },
        ]
    );
    press(&mut host, "clear-points");
    let emptied = property(&host.app_state(), "curve");
    assert_eq!(active_keys(&emptied), topology);
    let PropertyValue::ParametricCurves(base) = emptied.static_value() else {
        panic!("curve base")
    };
    assert!(base.channels()[0].is_empty());
    assert!(emptied.channels()[0].keyframes().iter().all(|key| {
            matches!(&key.value, AnimationChannelValue::ParametricCurves(value) if value.channels()[0].is_empty())
        }));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), edited);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), source);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);

    let sampled = press(&mut host, "delete-exact");
    assert_ne!(sampled, initial);
    let remaining = property(&host.app_state(), "curve");
    assert_eq!(
        remaining.channels()[0].keyframes(),
        std::slice::from_ref(later)
    );
    assert!(remaining.keyframe_at(earlier.time).is_none());
    assert_eq!(press(&mut host, "delete-all"), sampled);
    let cleared = property(&host.app_state(), "curve");
    assert!(!cleared.is_enabled() && cleared.channels()[0].keyframes().is_empty());
    let PropertyValue::ParametricCurves(base) = cleared.static_value() else {
        panic!("curve base")
    };
    assert_eq!(base.channels()[0].last().unwrap().y, 0.5);

    assert_eq!(press(&mut host, "copy-back"), sampled);
    let restored = property(&host.app_state(), "curve");
    let [restored_key] = restored.channels()[0].keyframes() else {
        panic!("one full copy")
    };
    assert_eq!(restored_key.time, copied.time);
    assert_eq!(&restored_key.value, &later.value);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), cleared);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), restored);
    assert_eq!(property(&host.app_state(), "target"), mirror);
}

#[test]
#[ignore = "requires the published Natron Misc bundle and a rebuilt product"]
fn published_colorlookup_set_rgb_commits_once_and_reopens_for_float_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::{ParametricCurves, ParametricPoint, PropertyValue};
    const TEST: &str =
            "app_ui::host::tests::openfx::published_colorlookup_set_rgb_commits_once_and_reopens_for_float_export";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_COLORLOOKUP_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project_with_identifier(
        extent,
        &binary,
        Some("net.sf.openfx.ColorLookupPlugin"),
    );
    let target = [0.125_f64, 0.25, 0.5, 0.625];
    let lookup_path = |name| {
        mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        )
    };
    let read_curves = |state: &AppState| -> ParametricCurves {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let PropertyValue::ParametricCurves(curves) =
            effect.properties.property(&lookup_path("lookupTable")).unwrap().static_value()
        else {
            panic!("ColorLookup must expose the typed curve parameter")
        };
        curves.clone()
    };
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    clip.set_solid_color(Color::BLACK).unwrap();
    let effect = &mut clip.effects[0];
    for (name, value) in [("source", [0.0, 0.0, 0.0, 1.0]), ("target", target)] {
        let id = effect
            .properties
            .property(&lookup_path(name))
            .unwrap()
            .descriptor
            .parameter_id()
            .clone();
        effect
            .set_static_value_by_parameter(&id, PropertyValue::DoubleColor(value))
            .unwrap();
    }
    let press = || {
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "setRGB".to_owned(),
            },
        ))
        .into_external_action()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("inspector.toml"), bounds);
    let before = read_curves(&host.app_state());
    let black = native_choice_picture(&mut host, bounds, effect_id);
    assert_eq!(black, [0, 0, 0, 255]);

    // Observe a genuine foreign proposal, then revoke its authoring time
    // before delivery. The effect must keep its original project curve.
    host.dispatch_editor_action(press()).unwrap();
    let stale = host.pending_openfx_state_command.take().expect("queued ColorLookup pulse");
    let proposal = stale
        .reply
        .recv_timeout(Duration::from_secs(3))
        .expect("native proposal")
        .unwrap()
        .unwrap();
    assert!(Instant::now() < stale.deadline);
    assert_eq!(
        proposal.edits.len(),
        1,
        "three channel writes form one curve proposal"
    );
    assert_eq!(read_curves(&host.app_state()), before);
    host.app_state.borrow_mut().seek(1).unwrap();
    let rejection = host.finish_openfx_state_command(stale, Ok(Some(proposal)));
    assert!(rejection.unwrap_err().to_string().contains("action author changed"));
    assert_eq!(read_curves(&host.app_state()), before);
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), black);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();

    host.dispatch_editor_action(press()).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    let mut expected = before.channels().to_vec();
    for (channel, value) in expected[1..4].iter_mut().zip(target) {
        channel[0] = ParametricPoint { x: 0.0, y: value };
    }
    let edited = ParametricCurves::new(before.domain(), expected).unwrap();
    assert_eq!(read_curves(&host.app_state()), edited);
    let preview = native_choice_picture(&mut host, bounds, effect_id);
    assert!(preview[2] > preview[1] && preview[1] > preview[0] && preview[0] > black[0]);
    assert_eq!(preview[3], black[3]);
    let after = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(owner.same_instance(after));
    assert_ne!(owner, after);

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read_curves(&host.app_state()), before);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), black);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read_curves(&host.app_state()), edited);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), preview);

    let archive = directory.path().join("lookup.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(archive).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read_curves(&reopened), edited);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), preview);
    let output = directory.path().join("lookup.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).unwrap();
    let [red, green, blue, _] = target.map(|value| value as f32);
    let pixels = vec![[red, green, blue, 1.0]; (extent * extent) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &pixels);
}

#[test]
#[ignore = "requires published Natron Misc and a matching Product binary"]
fn published_colorlookup_timeline_matches_preview_and_float_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::{InterpolationType, PropertyMutation};
    use mondrian_core::{
        FramePosition, ParametricCurves, ParametricPoint, PropertyHost, PropertyValue,
    };
    use mondrian_export::preset::TimelineExportRange;

    const TEST: &str =
        "app_ui::host::tests::openfx::published_colorlookup_timeline_matches_preview_and_float_export";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_COLORLOOKUP_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project_with_identifier(
        extent,
        &binary,
        Some("net.sf.openfx.ColorLookupPlugin"),
    );
    let key_frame = 2;
    let rgb = [0.125_f32, 0.25, 0.5];
    let inserted_rgb = [0.625_f32, 0.375, 0.1875];
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let key_time =
        TimelineTime::from_frame_position(FramePosition::new(key_frame, sequence.time_base()))
            .unwrap();
    let clip = sequence.find_clip_mut(clip_id).unwrap();
    clip.set_solid_color(Color::BLACK).unwrap();
    let effect = &mut clip.effects[0];
    let (path, property) = effect
        .properties
        .iter()
        .find(|(_, property)| matches!(property.static_value(), PropertyValue::ParametricCurves(_)))
        .unwrap();
    assert!(property.descriptor.schema.is_animatable);
    let path = path.to_owned();
    let PropertyValue::ParametricCurves(base) = property.static_value() else {
        unreachable!("ColorLookup transfer parameter is parametric");
    };
    let mut channels = base.channels().to_vec();
    for (channel, value) in channels[1..4].iter_mut().zip(rgb) {
        channel[0] = ParametricPoint { x: 0.0, y: f64::from(value) };
    }
    let changed = ParametricCurves::new(base.domain(), channels).unwrap();
    effect
        .apply_property_mutation(PropertyMutation::EnableAnimation {
            path: path.clone(),
            time: TimelineTime::ZERO,
        })
        .unwrap();
    effect
        .apply_property_mutation(PropertyMutation::WriteValue {
            path: path.clone(),
            time: key_time,
            value: PropertyValue::ParametricCurves(changed),
            interpolation: InterpolationType::Hold,
        })
        .unwrap();
    for (name, value) in [
        ("source", [0.0, 0.0, 0.0, 1.0]),
        (
            "target",
            [
                inserted_rgb[0] as f64,
                inserted_rgb[1] as f64,
                inserted_rgb[2] as f64,
                1.0,
            ],
        ),
    ] {
        let target_path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: target_path,
                value: PropertyValue::DoubleColor(value),
            })
            .unwrap();
    }

    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    state.seek(key_frame - 1).unwrap();
    let mut host = native_choice_host(state, directory.path().join("inspector.toml"), bounds);
    let before = native_choice_picture(&mut host, bounds, effect_id);
    assert_eq!(before, [0, 0, 0, 255]);
    host.app_state.borrow_mut().seek(key_frame).unwrap();
    host.refresh_window_preview_state();
    let after = native_choice_picture(&mut host, bounds, effect_id);
    assert!(after[2] > after[1] && after[1] > after[0] && after[0] > 0);
    assert_eq!(after[3], before[3]);
    host.app_state.borrow_mut().seek(key_frame - 1).unwrap();
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), before);

    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    host.dispatch_editor_action(
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "setRGB".to_owned(),
            },
        ))
        .into_external_action(),
    )
    .unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    let inserted = native_choice_picture(&mut host, bounds, effect_id);
    assert!(inserted[0] > inserted[1] && inserted[1] > inserted[2] && inserted[2] > 0);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
    let authored = host.app_state();
    let sequence = authored.active_sequence().unwrap();
    let property = sequence.find_clip(clip_id).unwrap().effects[0]
        .properties
        .property(&path)
        .unwrap();
    assert_eq!(
        property
            .keyframe_times()
            .iter()
            .map(|time| { time.to_frame_coordinate(sequence.settings.frame_rate).unwrap() })
            .collect::<Vec<_>>(),
        [0.0, 1.0, 2.0]
    );
    drop(authored);

    let output = directory.path().join("lookup-timeline.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea {
        start_frame: key_frame - 2,
        end_frame_exclusive: key_frame + 1,
    };
    let job = state.enqueue_timeline_export(request).unwrap();
    let pixel_count = (extent * extent) as usize;
    let black = vec![[0.0, 0.0, 0.0, 1.0]; pixel_count];
    let edited = vec![[inserted_rgb[0], inserted_rgb[1], inserted_rgb[2], 1.0]; pixel_count];
    let lit = vec![[rgb[0], rgb[1], rgb[2], 1.0]; pixel_count];
    assert_viewer_export_frames(&mut state, job, &output, &[&black, &edited, &lit]);
}

#[test]
#[ignore = "requires BytesDefaultProbe and a rebuilt product"]
fn inspector_openfx_button_commits_private_bytes_to_the_clip_and_undoes() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    const TEST: &str =
        "app_ui::host::tests::openfx::inspector_openfx_button_commits_private_bytes_to_the_clip_and_undoes";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_DEFAULT_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.active_sequence().unwrap().settings.validate().unwrap();
    let target = VisualEffectTargetPayload { clip_id, effect_id };
    let make_action = |name: &str| {
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload { target, name: name.to_owned() },
        ))
        .into_external_action()
    };
    let read_value = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("payload"),
        );
        let mondrian_core::PropertyValue::Bytes(value) =
            effect.properties.property(&path).unwrap().static_value()
        else {
            panic!("one Bytes parameter")
        };
        value.clone()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("inspector.toml"), bounds);
    native_choice_picture(&mut host, bounds, effect_id);
    let shown = host.presented_openfx_frame(effect_id.into()).unwrap();
    let before = read_value(&host.app_state());
    assert_eq!(before.as_slice().len(), 10 * 1024 * 1024);
    assert!(!app_state_action_enabled(
        &make_action("disabled"),
        &host.app_state.borrow()
    ));
    assert!(!app_state_action_enabled(
        &make_action("payload"),
        &host.app_state.borrow()
    ));

    let actions = PendingUiActions::default();
    actions.push(make_action("apply-opaque"));
    host.drain_pending_actions(&actions, bounds, &NoopPlatformService);
    assert!(host.pending_openfx_state_command.is_some());
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(read_value(&host.app_state()).as_slice(), &[42]);
    native_choice_picture(&mut host, bounds, effect_id);
    let after = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(shown.origin().same_instance(after.origin()));

    host.dispatch_editor_action(make_action("no-op")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(read_value(&host.app_state()).as_slice(), &[42]);
    native_choice_picture(&mut host, bounds, effect_id);
    let no_op = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(after.origin().same_instance(no_op.origin()));
    assert_ne!(after.origin(), no_op.origin());

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read_value(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    let saved = read_value(&host.app_state());
    assert_eq!(saved.as_slice(), &[42]);

    let project = dir.path().join("button-state.mdp");
    host.dispatch_editor_action(Action::SaveProjectAs(project.clone())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while host.app_state().current_project_path() != Some(project.as_path()) {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "project save did not publish: {:?}",
            host.app_state().status_hint()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(project.is_file());
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.open_project_file(project).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read_value(&reopened), saved);
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    let [red, green, blue, alpha] = native_choice_picture(&mut host, bounds, effect_id);
    assert!(red > green && blue > green && alpha == u8::MAX);
    let cold = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(!cold.origin().same_instance(no_op.origin()));

    let output = dir.path().join("button-state.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).expect("cold native export admission");
    // The probe reports the live byte in red and the value read during
    // CreateInstance in blue. Both must come from the reopened archive.
    let marker = f32::from(saved.as_slice()[0]);
    let pixels = vec![[marker, 0.0, marker, 1.0]; (extent * extent) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &pixels);
}

fn native_choice_host(state: AppState, preferences: PathBuf, bounds: Rect) -> AppUiHost {
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), preferences);
    TreeWalker::layout(host.active_root_mut(), bounds);
    host.request_viewer_cpu_fallback("exercise the actual CPU raster path");
    host.refresh_window_preview_state();
    host
}

fn native_choice_picture(
    host: &mut AppUiHost,
    bounds: Rect,
    occurrence: impl Into<mondrian_effects::EffectProcessorOccurrenceId>,
) -> [u8; 4] {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    let occurrence = occurrence.into();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        host.poll_background_tasks(bounds);
        if let Some(frame) = host.presented_openfx_frame(occurrence) {
            assert_eq!(frame.worker(), ViewerOverlayWorker::CpuFallback);
            if let ViewerPreviewState::Ready(ViewerFrameContent::Raster(raster)) =
                &*host.window_preview_state.borrow()
            {
                let center = (raster.height as usize / 2 * raster.width as usize
                    + raster.width as usize / 2)
                    * 4;
                return <[u8; 4]>::try_from(&raster.rgba[center..center + 4]).unwrap();
            }
        }
        if Instant::now() >= deadline {
            let preview = host.window_preview_state.borrow();
            let state = match &*preview {
                ViewerPreviewState::Unavailable(reason) => format!("{reason:?}"),
                ViewerPreviewState::Ready(_) => "ready without matching native origin".into(),
                ViewerPreviewState::Stale(_) => "stale raster".into(),
                other => format!("{other:?}"),
            };
            let diagnostics = host.preview_service.diagnostics();
            let app = host.app_state();
            let processor_ceiling =
                app.execution_resource_decision().preview.effect_cache.max_processor_bytes;
            panic!(
                    "native raster was not presented at frame {}: {state}; ready={}, loading={}, unavailable={}, processor ceiling={processor_ceiling}, feedback={:?}, {:?}",
                    app.current_frame(),
                    diagnostics.ready_frames,
                    diagnostics.loading_frames,
                    diagnostics.unavailable_frames,
                    app.processor_feedback,
                    diagnostics.unavailability,
                );
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn keyed_inspector_control<'a>(widget: &'a dyn Widget, key: &str) -> Option<&'a dyn Widget> {
    if widget.control_inspection_state().is_some_and(|state| state.key == key) {
        return Some(widget);
    }
    (0..widget.child_count()).find_map(|index| keyed_inspector_control(widget.child(index)?, key))
}

fn group_control_name(widget: &dyn Widget, key: &str) -> Option<String> {
    keyed_inspector_control(widget, key)?.accessibility()?.name
}

#[test]
#[ignore = "requires the TransitionProbe button mode and matching Product"]
fn native_transition_button_commits_sequence_values_and_keys_atomically() {
    use crate::app::product_action::{
        VideoTransitionPressButtonPayload, VideoTransitionProductAction,
    };
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use crate::openfx_effect::openfx_parameter_path;
    use mondrian_core::automation::{AnimationChannelValue, ParameterValueWrite};
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_core::AccessibilityRole;
    use mondrian_ui_events::EventRouter;

    let (mut state, id) = native_transition_inspector_project("inspector_button", true);
    let installs = state.take_completed_openfx_installs();
    assert_eq!(installs.len(), 1);
    let frame = state.current_frame();
    let time = state.current_timeline_time().unwrap().unwrap();
    let rate = state.active_sequence().unwrap().settings.frame_rate;
    let snapshot = |state: &AppState| {
        let transition = &state.active_sequence().unwrap().video_transitions[0];
        assert_eq!(transition.id, id);
        let property = |name| transition.properties.property(&openfx_parameter_path(name)).unwrap();
        let scalar = property("GroupedValue").static_value().clone();
        let bytes = property("ButtonKeys").channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("expected a Bytes key")
                };
                (key.time, value.as_slice().to_vec())
            })
            .collect::<Vec<_>>();
        (scalar, bytes)
    };
    let before = snapshot(&state);
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before_history = history(&state);
    let gate = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property(&openfx_parameter_path("EnableSampling"))
        .unwrap()
        .address();
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("transition-button.toml"),
        bounds,
    );
    let initial = native_choice_picture(&mut host, bounds, id);
    let owner = host.presented_native_effect_frame(id.into()).unwrap();
    let button_key = format!("inspector.transition.{id}.button.ApplySampling");
    let button =
        keyed_inspector_control(host.active_root(), &button_key).expect("live Transition button");
    let caption = button.accessibility().unwrap().name.unwrap();
    let button = button.id();
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, button, &pending);
    for event in [
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        host.pending_openfx_state_command.is_some(),
        "the Inspector button must submit to the resident worker"
    );
    settle_openfx_inspector_button(&mut host, bounds);
    let after = snapshot(&host.app_state());
    let PropertyValue::Double(old) = &before.0 else {
        panic!("expected a Double")
    };
    assert_eq!(after.0, PropertyValue::Double(*old + 0.25));
    let [(key_time, value)] = after.1.as_slice() else {
        panic!("one authored Bytes key")
    };
    assert_eq!(
        key_time.to_frame_coordinate(rate).unwrap(),
        time.to_frame_coordinate(rate).unwrap() + 0.5
    );
    assert_eq!(value.as_slice(), &[42]);
    assert_eq!(history(&host.app_state()), before_history + 1);
    let edited = native_choice_picture(&mut host, bounds, id);
    assert!(edited[0] > initial[0]);
    assert!(owner.same_instance(host.presented_native_effect_frame(id.into()).unwrap()));

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), before);
    assert_eq!(native_choice_picture(&mut host, bounds, id), initial);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(native_choice_picture(&mut host, bounds, id), edited);

    let press = |name: &str| {
        ProductAction::VideoTransition(VideoTransitionProductAction::PressButton(
            VideoTransitionPressButtonPayload { transition_id: id, name: name.to_owned() },
        ))
        .into_external_action()
    };
    let history_before_rejection = history(&host.app_state());
    host.dispatch_editor_action(press("RejectSampling")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(history(&host.app_state()), history_before_rejection);
    assert_eq!(native_choice_picture(&mut host, bounds, id), edited);

    let archive = directory.path().join("transition-button.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    pending.push(
        InspectorPropertyTarget::VideoTransition { transition_id: id, parameter: gate }
            .write_action(|parameter| ParameterValueWrite::Value {
                parameter,
                value: PropertyValue::Bool(false),
            }),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    native_choice_picture(&mut host, bounds, id);
    fn disabled_button(widget: &dyn Widget, name: &str) -> bool {
        widget.accessibility().is_some_and(|control| {
            control.role == AccessibilityRole::Button
                && control.name.as_deref() == Some(name)
                && control.state.disabled
                && !widget.can_focus()
        }) || (0..widget.child_count())
            .any(|index| widget.child(index).is_some_and(|child| disabled_button(child, name)))
    }
    assert!(disabled_button(host.active_root(), &caption));
    let disabled_history = history(&host.app_state());
    host.dispatch_editor_action(press("ApplySampling")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(history(&host.app_state()), disabled_history);
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.schedule_openfx_catalog_restore(installs);
    settle_inspector_openfx_catalog(&mut reopened);
    reopened.open_project_file(archive).unwrap();
    reopened.seek(frame).unwrap();
    assert_eq!(snapshot(&reopened), after);
    let mut reopened = native_choice_host(
        reopened,
        directory.path().join("reopened-transition.toml"),
        bounds,
    );
    assert_eq!(native_choice_picture(&mut reopened, bounds, id), edited);
}

#[test]
#[ignore = "requires the grouped TransitionProbe and matching Product"]
fn native_transition_inspector_uses_sequence_owned_group_editability() {
    exercise_native_transition_group_presentation(false);
}

#[test]
#[ignore = "requires the visibility mode of TransitionProbe and matching Product"]
fn native_transition_inspector_hides_and_restores_a_runtime_group() {
    exercise_native_transition_group_presentation(true);
}

fn native_transition_inspector_project(
    mode: &str,
    install: bool,
) -> (AppState, mondrian_core::VideoTransitionId) {
    use crate::app::product_action::{
        VideoTransitionCreateRegisteredPayload, VideoTransitionHandlePolicy,
        VideoTransitionProductAction, VisualEffectInstallOpenFxBundlePayload,
        VisualEffectProductAction,
    };
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::{definition_key_for_plugin, register_selected_openfx_transition};
    use crate::openfx_host::OpenFxContext;

    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_BINARY").unwrap());
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_TRANSITION_MODE").as_deref(),
        Ok(mode)
    );
    let inspection = inspect_openfx_binary(&product, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.transition").unwrap();
    let mut state = workspace_app_state();
    let definition_key = if install {
        let key =
            definition_key_for_plugin(&inspection, plugin, OpenFxContext::Transition).unwrap();
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                    VisualEffectInstallOpenFxBundlePayload {
                        path: binary.ancestors().nth(3).unwrap().to_path_buf(),
                        context: OpenFxContext::Transition,
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
        settle_inspector_openfx_catalog(&mut state);
        key
    } else {
        register_selected_openfx_transition(&product, &inspection, plugin).unwrap()
    };
    let asset = state.create_solid_color_asset(Some("Transition Inspector endpoints")).unwrap();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(32, 32);
    sequence.settings.preview.resolution_scale = 1.0;
    let track = &mut sequence.video_tracks[0];
    let duration = TimelineTime::new(4, 1).unwrap();
    let left = Clip::new_solid_color(asset, Color::BLACK, TimelineTime::ZERO, duration).unwrap();
    let right = Clip::new_solid_color(asset, Color::WHITE, duration, duration).unwrap();
    let (left_clip_id, right_clip_id) = (left.id, right.id);
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    let requested_range = state
        .default_video_transition_creation_range(left_clip_id, right_clip_id)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
                VideoTransitionCreateRegisteredPayload {
                    definition_key,
                    left_clip_id,
                    right_clip_id,
                    requested_range,
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let id = state.selected_video_transition().unwrap().transition_id;
    let sequence = state.active_sequence().unwrap();
    let cut = sequence
        .find_clip(right_clip_id)
        .unwrap()
        .position
        .to_frame_position(
            sequence.settings.frame_rate,
            mondrian_core::FrameRounding::Nearest,
        )
        .unwrap()
        .frame;
    state.seek(cut).unwrap();
    (state, id)
}

fn settle_inspector_openfx_catalog(state: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !state.poll_openfx_catalog() {
        assert!(
            Instant::now() < deadline,
            "OpenFX Inspector Catalog did not settle"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn exercise_native_transition_group_presentation(secret: bool) {
    use crate::app_ui::panels::inspector_groups::{InspectorEffectOwner, ToggleEffectGroup};
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use crate::openfx_effect::openfx_parameter_path;
    use mondrian_core::{automation::ParameterValueWrite, PropertyValue};
    use mondrian_effects::EffectProcessorPresentationTarget;

    let mode = if secret {
        "inspector_visibility"
    } else {
        "inspector_group"
    };
    let (state, id) = native_transition_inspector_project(mode, false);
    let sequence = state.active_sequence().unwrap();
    let property = |name| {
        sequence.video_transitions[0]
            .properties
            .property(&openfx_parameter_path(name))
            .unwrap()
            .address()
    };
    let gate = InspectorPropertyTarget::VideoTransition {
        transition_id: id,
        parameter: property("EnableSampling"),
    };
    let grouped = InspectorPropertyTarget::VideoTransition {
        transition_id: id,
        parameter: property("GroupedValue"),
    };
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("transition-group.toml"),
        bounds,
    );
    let pending = PendingUiActions::default();
    let write = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let group = || {
        ToggleEffectGroup {
            owner: InspectorEffectOwner::VideoTransition(id),
            group_id: "Sampling".into(),
        }
        .action()
    };
    let control_key = format!("inspector.transition.{id}.group.Sampling");
    let open_name =
        group_control_name(host.active_root(), &control_key).expect("Transition Group header");
    let no_edit_history = host.app_state().authoring_history().unwrap().diagnostics();
    pending.push(group());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_ne!(
        group_control_name(host.active_root(), &control_key).unwrap(),
        open_name
    );
    pending.push(group());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        group_control_name(host.active_root(), &control_key).unwrap(),
        open_name
    );
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics(),
        no_edit_history
    );

    native_choice_picture(&mut host, bounds, id);
    let original = host.presented_native_effect_frame(id.into()).unwrap();
    assert!(host.presented_openfx_layer_projection(id.into()).is_none());
    for enabled in [false, true] {
        write(&mut host, &gate, PropertyValue::Bool(enabled));
        native_choice_picture(&mut host, bounds, id);
        let current = host.presented_native_effect_frame(id.into()).unwrap();
        assert!(current.same_instance(original));
        assert_eq!(
            host.root.inspector_parameter_enabled(&grouped),
            Some(enabled)
        );
        assert_eq!(
            group_control_name(host.active_root(), &control_key).is_some(),
            !secret || enabled
        );
        let read_value = |state: &AppState| {
            state.active_sequence().unwrap().video_transitions[0]
                .properties
                .property(&openfx_parameter_path("GroupedValue"))
                .unwrap()
                .static_value()
                .clone()
        };
        let (value, history) = {
            let state = host.app_state();
            let rows = state
                .processor_feedback
                .presented_parameter_presentation(id, || Some(current))
                .unwrap();
            assert_eq!(
                rows.iter().find_map(|row| match &row.target {
                    EffectProcessorPresentationTarget::Group(name) if name == "Sampling" => {
                        Some((row.enabled, row.group_secret))
                    }
                    _ => None,
                }),
                (!enabled).then_some(if secret {
                    (None, Some(true))
                } else {
                    (Some(false), None)
                })
            );
            let PropertyValue::Double(value) = read_value(&state) else {
                panic!("expected an authored Double")
            };
            (
                value,
                state.authoring_history().unwrap().diagnostics().undo_entries,
            )
        };
        write(&mut host, &grouped, PropertyValue::Double(value + 0.25));
        let state = host.app_state();
        assert_eq!(
            read_value(&state),
            PropertyValue::Double(if enabled { value + 0.25 } else { value })
        );
        assert_eq!(
            state.authoring_history().unwrap().diagnostics().undo_entries,
            history + usize::from(enabled)
        );
    }
}

#[test]
#[ignore = "requires unmodified OpenFX Basic bundle and the matching Product"]
fn native_basic_inspector_rechecks_enabledness_and_preserves_authored_curve() {
    exercise_basic_inspector_editability(false);
}

#[test]
#[ignore = "requires Basic with scaleR disabled in DescribeInContext and the matching Product"]
fn native_basic_initially_disabled_parameter_keeps_its_author_identity() {
    exercise_basic_inspector_editability(true);
}

#[test]
#[ignore = "requires the official Basic with a disabled Components group and the matching Product"]
fn native_basic_inspector_rechecks_group_before_using_leaf_feedback() {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (state, clip_id, effect_id) = native_filter_project(32, &binary);
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    let property = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1
    };
    let red = property("red").address();
    let switch = property("Scale Individual Components").address();
    let original = property("red").clone();
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("basic-group.toml"), bounds);
    let pending = PendingUiActions::default();
    let action = |parameter, value| {
        InspectorPropertyTarget::Effect { clip_id, effect_id, parameter }
            .write_action(|parameter| ParameterValueWrite::Value { parameter, value })
    };

    native_choice_picture(&mut host, bounds, effect_id);
    pending.push(action(switch, PropertyValue::Bool(true)));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    native_choice_picture(&mut host, bounds, effect_id);
    {
        let state = host.app_state();
        let rows = state
            .processor_feedback
            .presented_parameter_presentation(effect_id, || {
                host.presented_native_effect_frame(effect_id.into())
            })
            .expect("exact worker presentation for the displayed frame");
        let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
        let (path, _) = effect.properties.property_by_address(&red).unwrap();
        assert!(
            crate::app_ui::inspector_choice::presented_enabled(rows, effect_id, path, false),
            "the native leaf must be enabled independently of its enclosing Group"
        );
    }
    let history = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    let PropertyValue::Double(value) = original.static_value() else {
        panic!("Basic red is a Double");
    };
    pending.push(action(red.clone(), PropertyValue::Double(value + 1.0)));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let state = host.app_state();
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    assert_eq!(
        effect.properties.property_by_address(&red).unwrap().1,
        &original
    );
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history
    );
}

#[test]
#[ignore = "requires the SDK Basic nested Group runtime fixture and matching Product"]
fn native_basic_inspector_tracks_live_nested_group_editability() {
    exercise_basic_nested_group_presentation(false);
}

#[test]
#[ignore = "requires the SDK Basic nested-visibility fixture and matching Product"]
fn native_basic_inspector_hides_and_restores_a_runtime_group() {
    exercise_basic_nested_group_presentation(true);
}

fn exercise_basic_nested_group_presentation(secret: bool) {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_effects::EffectProcessorPresentationTarget;

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (state, clip_id, effect_id) = native_filter_project(32, &binary);
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    let address = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1
            .address()
    };
    let red = address("red");
    let scale_components = address("Scale Individual Components");
    let target = |parameter| InspectorPropertyTarget::Effect { clip_id, effect_id, parameter };
    let red_target = target(red.clone());
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("basic-runtime-group.toml"),
        bounds,
    );
    let pending = PendingUiActions::default();
    let write = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };

    let control_key = format!("inspector.effect.{clip_id}.{effect_id}.group.runtimeOuter");
    let mut owner = None;
    for enabled in [false, true, false, true] {
        write(
            &mut host,
            &target(scale_components.clone()),
            PropertyValue::Bool(enabled),
        );
        native_choice_picture(&mut host, bounds, effect_id);
        let current = host.presented_native_effect_frame(effect_id.into()).unwrap();
        let first: &mut crate::openfx_host::OpenFxNativeFrameIdentity =
            owner.get_or_insert(current);
        assert!(
            first.same_instance(current),
            "Group updates must use the same worker instance"
        );
        assert_eq!(
            host.root.inspector_parameter_enabled(&red_target),
            Some(enabled)
        );
        assert_eq!(
            group_control_name(host.active_root(), &control_key).is_some(),
            !secret || enabled
        );
        {
            let state = host.app_state();
            let rows = state
                .processor_feedback
                .presented_parameter_presentation(effect_id, || Some(current))
                .expect("exact feedback for the displayed frame");
            let group_rows = rows
                .iter()
                .filter_map(|row| match &row.target {
                    EffectProcessorPresentationTarget::Group(id) => {
                        Some((id.as_str(), row.enabled, row.group_secret))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let expected = (!enabled).then_some(if secret {
                ("runtimeOuter", None, Some(true))
            } else {
                ("runtimeOuter", Some(false), None)
            });
            assert_eq!(
                group_rows.as_slice(),
                expected.as_slice(),
                "only the changed Group is reported"
            );
            let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
            let (path, _) = effect.properties.property_by_address(&red).unwrap();
            assert!(crate::app_ui::inspector_choice::presented_enabled(
                rows, effect_id, path, false
            ));
        }

        let read_red = |host: &AppUiHost| {
            let state = host.app_state();
            state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
                .properties
                .property_by_address(&red)
                .unwrap()
                .1
                .static_value()
                .clone()
        };
        let PropertyValue::Double(value) = read_red(&host) else {
            panic!("Basic red is a Double");
        };
        let history = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
        write(&mut host, &red_target, PropertyValue::Double(value + 1.0));
        assert_eq!(
            read_red(&host),
            PropertyValue::Double(value + f64::from(u8::from(enabled)))
        );
        assert_eq!(
            host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
            history + usize::from(enabled)
        );
    }
}

fn exercise_basic_inspector_editability(initially_disabled: bool) {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::{AccessibilityRole, AccessibilityValue};

    fn shows_red_control(widget: &dyn Widget, value: f64, enabled: bool) -> bool {
        widget.accessibility().is_some_and(|node| {
                node.role == AccessibilityRole::Slider
                    && matches!(node.value, Some(AccessibilityValue::Number { value: actual, .. }) if actual == value)
                    && node.state.disabled == !enabled
            }) || (0..widget.child_count()).any(|index| {
                widget.child(index).is_some_and(|child| shows_red_control(child, value, enabled))
            })
    }

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (mut state, clip_id, effect_id) = native_filter_project(32, &binary);
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let effect = &mut sequence.find_clip_mut(clip_id).unwrap().effects[0];
    let path = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .0
            .to_owned()
    };
    let red_path = path("red");
    let switch_path = path("Scale Individual Components");
    assert_eq!(
        effect
            .properties
            .property(&red_path)
            .unwrap()
            .descriptor
            .ui_metadata
            .initially_disabled,
        initially_disabled,
        "Basic fixture descriptor"
    );
    effect.properties.enable_animation(&red_path, TimelineTime::ZERO).unwrap();
    let red = effect.properties.property(&red_path).unwrap().address();
    let switch = effect.properties.property(&switch_path).unwrap().address();
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[ParameterValueWrite::Value {
                parameter: red.clone(),
                value: PropertyValue::Double(2.0),
            }]
        )
        .unwrap());
    let target = |parameter| InspectorPropertyTarget::Effect { clip_id, effect_id, parameter };
    let red_target = target(red.clone());
    let switch_target = target(switch);
    let red_property = |host: &AppUiHost| {
        let state = host.app_state();
        state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
            .properties
            .property_by_address(&red)
            .unwrap()
            .1
            .clone()
    };
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("basic.toml"), bounds);
    let pending = PendingUiActions::default();
    let dispatch = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };

    if initially_disabled {
        assert!(host.presented_native_effect_frame(effect_id.into()).is_none());
        assert!(shows_red_control(host.active_root(), 2.0, false));
        let original = red_property(&host);
        dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
        assert_eq!(
            red_property(&host),
            original,
            "edit before the first native frame"
        );
    }
    let off = native_choice_picture(&mut host, bounds, effect_id);
    let original = red_property(&host);
    assert!(original.is_animated());
    assert_eq!(
        host.root.inspector_parameter_enabled(&red_target),
        Some(false)
    );
    assert!(shows_red_control(host.active_root(), 2.0, false));

    let group_action = || {
        crate::app_ui::panels::inspector_groups::ToggleEffectGroup {
            owner: crate::app_ui::panels::inspector_groups::InspectorEffectOwner::Effect {
                clip_id,
                effect_id,
            },
            group_id: "componentScales".into(),
        }
        .action()
    };
    let history_before = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    pending.push(group_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(!shows_red_control(host.active_root(), 2.0, false));
    host.refresh_root_models();
    assert!(!shows_red_control(host.active_root(), 2.0, false));
    pending.push(group_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(shows_red_control(host.active_root(), 2.0, false));
    assert_eq!(red_property(&host), original);
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history_before,
        "expansion is local view state"
    );
    let ready = host.window_preview_state.replace(ViewerPreviewState::Loading);
    host.refresh_root_models();
    assert!(host.presented_native_effect_frame(effect_id.into()).is_none());
    assert!(shows_red_control(host.active_root(), 2.0, false));
    let history_before = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
    assert_eq!(red_property(&host), original, "queued edit while disabled");
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history_before
    );
    host.window_preview_state.replace(ready);

    dispatch(&mut host, &switch_target, PropertyValue::Bool(true));
    let on = native_choice_picture(&mut host, bounds, effect_id);
    assert!(on[0] > off[0]);
    assert_eq!(
        red_property(&host),
        original,
        "switch must retain the authored keys"
    );
    assert_eq!(
        host.root.inspector_parameter_enabled(&red_target),
        Some(true)
    );
    assert!(shows_red_control(host.active_root(), 2.0, true));
    dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
    let edited_picture = native_choice_picture(&mut host, bounds, effect_id);
    assert!(edited_picture[0] > on[0]);
    let edited = red_property(&host);
    assert_ne!(edited, original);
    assert!(edited.is_animated());

    if initially_disabled {
        let path = directory.path().join("basic-enabled.mdp");
        host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
        host.preview_service.shutdown();
        drop(host);
        let mut reopened = AppState::new();
        reopened.open_project_file(path).unwrap();
        reopened.select_effect_by_id(clip_id, effect_id).unwrap();
        host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
        assert_eq!(
            red_property(&host),
            edited,
            "same authored parameter after reopening"
        );
        assert_eq!(
            native_choice_picture(&mut host, bounds, effect_id),
            edited_picture
        );
        assert!(shows_red_control(host.active_root(), 3.0, true));
    }

    dispatch(&mut host, &switch_target, PropertyValue::Bool(false));
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), off);
    assert!(shows_red_control(host.active_root(), 3.0, false));
    assert_eq!(red_property(&host), edited);
}

#[test]
#[ignore = "requires the native SessionProbe strchoice_inspector_domain fixture and built product"]
fn native_inspector_strchoice_presents_edits_reopens_and_exports() {
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::{AccessibilityRole, KeyCode};
    use mondrian_ui_events::EventRouter;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    state.seek(4).unwrap();

    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let picture = |host: &mut AppUiHost| native_choice_picture(host, bounds, effect_id);
    let selected_key = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap()
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == "Mode")
            .unwrap()
            .1
            .static_value()
            .clone()
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;

    let mut host = native_choice_host(state, directory.path().join("initial.toml"), bounds);
    let initial = picture(&mut host);
    assert_eq!(
        selected_key(&host.app_state()),
        PropertyValue::Enum("vendor.green".into())
    );
    let revision = history(&host.app_state());
    let dropdown = inspection_control(
        host.active_root(),
        false,
        AccessibilityRole::Menu,
        Some("Initial choice"),
    )
    .expect("real Inspector StrChoice control");
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown, &pending);
    for key in [KeyCode::Enter, KeyCode::Home, KeyCode::Enter] {
        router.route(
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let runtime_key = PropertyValue::Enum("vendor.runtime".into());
    assert_eq!(selected_key(&host.app_state()), runtime_key);
    assert_eq!(history(&host.app_state()), revision + 1);
    let edited = picture(&mut host);
    assert!(
        edited[0] > initial[0],
        "actual native Viewer pixels changed"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().unwrap());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), initial);
    assert!(host.app_state.borrow_mut().redo_timeline().unwrap());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), edited);

    let path = directory.path().join("dynamic-choice.mdp");
    host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    assert_eq!(selected_key(&reopened), runtime_key);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(picture(&mut host), edited);

    let output = directory.path().join("instance-choice.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let expected = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &expected);
}

#[test]
#[ignore = "requires the native SessionProbe choice_instance_inspector_domain fixture and built product"]
fn native_inspector_ordinals_reject_stale_edits_reopen_and_export() {
    use crate::app_ui::inspector_choice::InstanceChoiceSelection;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_export::preset::TimelineExportRange;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::{AccessibilityRole, KeyCode};
    use mondrian_ui_events::EventRouter;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    let effect = &mut state
        .active_sequence_mut_uncommitted()
        .unwrap()
        .find_clip_mut(clip_id)
        .unwrap()
        .effects[0];
    let mut animate = |label| {
        let path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .0
            .to_owned();
        effect.properties.enable_animation(&path, TimelineTime::ZERO).unwrap();
        effect.properties.property(&path).unwrap().address()
    };
    let driver = animate("Expand ordinal menu");
    let choice = animate("mode");
    let grid = state.active_sequence().unwrap().time_base();
    let time_at =
        |frame| TimelineTime::from_frame_position(FramePosition::new(frame, grid)).unwrap();
    let choice_at = |state: &AppState, frame| {
        state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
            .properties
            .property_by_address(&choice)
            .unwrap()
            .1
            .evaluate(time_at(frame))
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    state.seek(1).unwrap();
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[ParameterValueWrite::Value {
                parameter: driver.clone(),
                value: PropertyValue::Bool(true),
            },]
        )
        .unwrap());

    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("ordinal.toml"), bounds);
    let picture = |host: &mut AppUiHost| native_choice_picture(host, bounds, effect_id);
    let control = |host: &AppUiHost, caption| {
        inspection_control(
            host.active_root(),
            false,
            AccessibilityRole::Menu,
            Some(caption),
        )
        .expect("presented ordinal Inspector control")
    };
    let initial = picture(&mut host);
    let initial_key = PropertyValue::Enum("1".into());
    let runtime_key = PropertyValue::Enum("3".into());
    assert_eq!(choice_at(&host.app_state(), 1), initial_key);
    let dropdown = control(&host, "Initial ordinal");
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown, &pending);
    for key in [KeyCode::Enter, KeyCode::Home, KeyCode::Enter] {
        router.route(
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    let queued = pending.take_all();
    let delayed = queued
        .iter()
        .find(|action| InstanceChoiceSelection::decode(action).is_some())
        .expect("actual widget emitted an instance selection")
        .clone();
    for action in queued {
        pending.push(action);
    }
    let revision = history(&host.app_state());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(choice_at(&host.app_state(), 1), runtime_key);
    assert_eq!(history(&host.app_state()), revision + 1);
    let edited = picture(&mut host);
    assert!(edited[0] > initial[0]);

    {
        let mut state = host.app_state.borrow_mut();
        state.seek(3).unwrap();
        assert!(state
            .set_effect_parameter_values(
                clip_id,
                effect_id,
                &[
                    ParameterValueWrite::Value {
                        parameter: driver,
                        value: PropertyValue::Bool(false)
                    },
                    ParameterValueWrite::Value {
                        parameter: choice.clone(),
                        value: initial_key.clone()
                    },
                ]
            )
            .unwrap());
    }
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), initial);
    control(&host, "Initial ordinal");
    {
        let state = host.app_state();
        let rows = state
            .processor_feedback
            .presented_parameter_presentation(effect_id, || {
                host.presented_native_effect_frame(effect_id.into())
            })
            .unwrap();
        let menu = rows.iter().find(|row| !row.options.is_empty()).unwrap();
        assert!(!menu.options.iter().any(|option| option.key == "3"));
    }
    let revision = history(&host.app_state());
    pending.push(delayed);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(history(&host.app_state()), revision);
    assert_eq!(choice_at(&host.app_state(), 3), initial_key);

    let path = directory.path().join("instance-ordinal.mdp");
    host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    reopened.seek(1).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(choice_at(&reopened, 1), runtime_key);
    assert_eq!(choice_at(&reopened, 3), initial_key);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(picture(&mut host), edited);
    let control_id = control(&host, "Runtime ordinal");
    for (frame, caption, expected) in [
        (3, "Initial ordinal", initial),
        (2, "Runtime ordinal", edited),
        (0, "Initial ordinal", initial),
        (1, "Runtime ordinal", edited),
    ] {
        host.app_state.borrow_mut().seek(frame).unwrap();
        host.refresh_preview_state_without_rebuild();
        assert_eq!(picture(&mut host), expected, "frame {frame}");
        assert_eq!(control(&host, caption), control_id);
    }

    let output = directory.path().join("instance-ordinal.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 5 };
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let initial_pixels = vec![[0.25, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    let runtime_pixels = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_frames(
        &mut state,
        job,
        &output,
        &[
            &runtime_pixels,
            &runtime_pixels,
            &initial_pixels,
            &initial_pixels,
        ],
    );
}

#[test]
#[ignore = "requires the native SessionProbe strchoice_automated_dependency fixture and built product"]
fn native_strchoice_same_frame_automation_survives_reopen_and_public_export() {
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_export::preset::TimelineExportRange;
    use mondrian_ui_core::AccessibilityRole;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
    let path = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .map(|(path, _)| path.to_owned())
            .expect("fixture parameter")
    };
    let [driver, choice] = [path("Swap Mode"), path("Mode")];
    for path in [&driver, &choice] {
        effect.properties.enable_animation(path, TimelineTime::ZERO).unwrap();
    }
    let driver = effect.properties.property(&driver).unwrap().address();
    let choice = effect.properties.property(&choice).unwrap().address();
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let initial_history = history(&state);
    for (frame, swap, key) in [(1, true, "vendor.runtime"), (3, false, "vendor.green")] {
        state.seek(frame).unwrap();
        let writes = [
            ParameterValueWrite::Value {
                parameter: driver.clone(),
                value: PropertyValue::Bool(swap),
            },
            ParameterValueWrite::Value {
                parameter: choice.clone(),
                value: PropertyValue::Enum(key.into()),
            },
        ];
        assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    }
    assert_eq!(history(&state), initial_history + 2);

    let path = directory.path().join("dependent-automation.mdp");
    state.seek(1).unwrap();
    state.save_project_file_as(path.clone()).unwrap();
    state.close_project().unwrap();
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    reopened.seek(1).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    let at_runtime = native_choice_picture(&mut host, bounds, effect_id);
    let choice_control = |host: &AppUiHost, caption| {
        inspection_control(
            host.active_root(),
            false,
            AccessibilityRole::Menu,
            Some(caption),
        )
    };
    let dropdown = choice_control(&host, "Runtime option").expect("initial StrChoice control");
    let seek_picture = |host: &mut AppUiHost, frame, caption| {
        host.app_state.borrow_mut().seek(frame).unwrap();
        host.refresh_preview_state_without_rebuild();
        let picture = native_choice_picture(host, bounds, effect_id);
        assert_eq!(
            choice_control(host, caption),
            Some(dropdown),
            "frame {frame}"
        );
        picture
    };
    let initial = seek_picture(&mut host, 0, "Same");
    assert!(
        at_runtime[0] > initial[0],
        "cold reopened frame must select the dynamic key"
    );
    assert_eq!(seek_picture(&mut host, 2, "Runtime option"), at_runtime);
    assert_eq!(seek_picture(&mut host, 3, "Same"), initial);
    assert_eq!(seek_picture(&mut host, 1, "Runtime option"), at_runtime);

    let output = directory.path().join("dependent-automation.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    // Export has its own cold instance at the first animated frame.
    request.range = TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 5 };
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let initial_pixels = vec![[0.25, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    let runtime_pixels = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_frames(
        &mut state,
        job,
        &output,
        &[
            &runtime_pixels,
            &runtime_pixels,
            &initial_pixels,
            &initial_pixels,
        ],
    );
}

fn viewer_frame_export_request(
    state: &AppState,
    output_path: PathBuf,
) -> crate::app::exporting::TimelineExportRequest {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_core::{ColorSpace, WorkingColorSpace};
    use mondrian_export::preset::{
        ExportColorTarget, ExportOutputPolicy, ExportPreset, TimelineExportRange,
    };

    let sequence = state.active_sequence().unwrap();
    let context = sequence
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    let color_space = match context.working_color_space() {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.color_target = ExportColorTarget::Colorimetric(color_space);
    let frame = state.current_frame();
    TimelineExportRequest {
        preset,
        sequence_id: Some(sequence.id),
        range: TimelineExportRange::WorkArea { start_frame: frame, end_frame_exclusive: frame + 1 },
        output_path,
        output_policy: ExportOutputPolicy::CreateNew,
        broadcast_qc: None,
        regulatory_pse: None,
        frozen_ancillary: None,
    }
}

fn assert_viewer_export_pixels(
    state: &mut AppState,
    job_id: mondrian_core::JobId,
    output: &std::path::Path,
    working: &[[f32; 4]],
) {
    assert_viewer_export_frames(state, job_id, output, &[working]);
}

fn assert_viewer_export_frames(
    state: &mut AppState,
    job_id: mondrian_core::JobId,
    output: &std::path::Path,
    working_frames: &[&[[f32; 4]]],
) {
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "Viewer EXR did not complete: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    let frames = manifest["frames"].as_array().unwrap();
    assert_eq!(frames.len(), working_frames.len());
    for (index, (frame, &working)) in frames.iter().zip(working_frames).enumerate() {
        let file = output.join(frame["file_name"].as_str().unwrap());
        let decoded = exr::prelude::read_all_flat_layers_from_file(file).unwrap();
        assert_eq!(decoded.layer_data.len(), 1);
        let layer = &decoded.layer_data[0];
        assert_eq!(layer.size.width() * layer.size.height(), working.len());
        assert_eq!(layer.channel_data.list.len(), 4);
        for (lane, name) in ["R", "G", "B", "A"].into_iter().enumerate() {
            let channel = layer
                .channel_data
                .list
                .iter()
                .find(|channel| channel.name.to_string() == name)
                .unwrap();
            let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
                panic!("published {name} must retain Float32");
            };
            assert_eq!(samples.len(), working.len());
            for (exported, pixel) in samples.iter().zip(working) {
                assert_eq!(
                    exported.to_bits(),
                    pixel[lane].to_bits(),
                    "frame {index}, {name}"
                );
            }
        }
    }
}

fn authored_overlay_fixture(
    verify_pixels: bool,
    extent: u32,
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::register_selected_openfx_generator;

    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").expect("built product"));
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY")
            .expect("native Viewer overlay fixture"),
    );
    let inspection = inspect_openfx_binary(&helper, &binary).expect("inspect the selected module");
    let plugin = &inspection.plugins[0];
    let effect_type = register_selected_openfx_generator(&helper, &inspection, &plugin.identifier)
        .expect("register the native Generator");
    prepare_overlay_fixture(effect_type, verify_pixels, [extent; 2])
}

fn prepare_overlay_fixture(
    effect_type: mondrian_effects::EffectType,
    verify_pixels: bool,
    [width, height]: [u32; 2],
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    let geometry = mondrian_effects::EffectProjectGeometry::new(
        width,
        height,
        mondrian_core::SampleAspectRatio::SQUARE,
    )
    .expect("fixture project geometry");
    let effect =
        mondrian_effects::instantiate_effect_node_with_project_geometry(effect_type, geometry)
            .expect("authored native effect");
    let effect_id = effect.id;

    let mut state = workspace_app_state_with_timed_solid();
    let comparison_still = verify_pixels.then(|| native_overlay_test_still(&mut state));
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(width, height);
    let clip = &mut sequence.video_tracks[0].clips[0];
    clip.is_disabled = false;
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    state.seek(4).unwrap();

    (state, clip_id, effect_id, comparison_still)
}

fn native_overlay_test_still(state: &mut AppState) -> mondrian_core::GalleryStillId {
    use image::ImageEncoder;
    use mondrian_core::{GalleryColorStatistics, GalleryRasterColorSpace, GalleryStillRaster};

    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[255, 32, 16, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    state
        .dispatch_action(crate::app::ui_actions::gallery_capture_still_action(
            crate::app::product_action::GalleryCaptureStillPayload {
                name: "Overlay comparison".into(),
                presentation_fingerprint: [1; 32],
                raster: GalleryStillRaster {
                    width: 1,
                    height: 1,
                    color_space: GalleryRasterColorSpace::Srgb,
                    png,
                },
                statistics: GalleryColorStatistics {
                    sample_count: 1,
                    low_rgb: [1.0, 0.02, 0.005],
                    median_rgb: [1.0, 0.02, 0.005],
                    high_rgb: [1.0, 0.02, 0.005],
                },
            },
        ))
        .expect("capture the test comparison still");
    state.project_gallery().unwrap().stills[0].id
}

#[test]
fn native_frame_origins_follow_the_accepted_physical_viewer_output() {
    use crate::app::preview_execution::PreviewNativeFrameOrigins;
    use mondrian_effects::{
        EffectFloatProcessorInputRole, EffectFloatProcessorPreparation,
        EffectProcessorExecutionOrigin, EffectProcessorFeedback, EffectProcessorFeedbackBatch,
        EffectProcessorFeedbackReceipt, EffectProcessorFeedbackSnapshot, EffectProcessorRetention,
    };

    let mut state = workspace_app_state_with_timed_solid();
    let clip = &mut state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].clips[0];
    clip.is_disabled = false;
    let effect =
        mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Curves).unwrap();
    let effect_id = effect.id;
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    state.seek(4).unwrap();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-frame-presentation"),
    );
    TreeWalker::layout(host.active_root_mut(), Rect::new(0.0, 0.0, 1440.0, 900.0));
    let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
        panic!("expected a current GPU candidate");
    };
    let occurrence = effect_id.into();
    let feedback = EffectProcessorFeedback {
        owner: mondrian_core::EffectProcessorOwnerId::new(),
        origin: EffectProcessorExecutionOrigin::SupervisedChild {
            process_id: 41_u32.try_into().unwrap(),
        },
        snapshot: EffectProcessorFeedbackSnapshot::new(4, 12, 0, None, None, Vec::new()).unwrap(),
    };
    let receipt = EffectProcessorFeedbackReceipt {
        preparation: EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            occurrence_id: occurrence,
            width: frame.width,
            height: frame.height,
        },
        provider_revision: 1,
        retention: EffectProcessorRetention::Retained,
        frame_output: mondrian_effects::EffectProcessorFrameOutput::Raster,
        feedback,
    };
    let state = host.app_state.borrow();
    let snapshot = state.preview_execution_snapshot(Instant::now());
    let projection = OpenFxViewerLayerProjection::new(
        [frame.width, frame.height],
        [0.5, -0.25, 8.0, 0.25, 0.5, 12.0],
        [frame.width, frame.height],
    )
    .unwrap();
    let other_projection = OpenFxViewerLayerProjection::new(
        [frame.width, frame.height],
        [-0.5, 0.0, 24.0, 0.0, 0.5, 16.0],
        [frame.width, frame.height],
    )
    .unwrap();
    let mut auxiliary = EffectProcessorFeedbackBatch::new();
    auxiliary
        .push(EffectProcessorFeedbackReceipt {
            frame_output: mondrian_effects::EffectProcessorFrameOutput::Diagnostic,
            ..receipt.clone()
        })
        .unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(other_projection, auxiliary.iter());
    assert!(origins.retain_unique(&auxiliary).is_none());

    let mut evicted = EffectProcessorFeedbackBatch::new();
    evicted
        .push(EffectProcessorFeedbackReceipt {
            retention: EffectProcessorRetention::Evicted,
            ..receipt.clone()
        })
        .unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, evicted.iter());
    assert!(origins.retain_unique(&evicted).is_none());

    let mut first_layer = EffectProcessorFeedbackBatch::new();
    first_layer.push(receipt.clone()).unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, first_layer.iter());
    evicted.append(first_layer.clone()).unwrap();
    assert!(origins.retain_unique(&evicted).is_none());

    let other_occurrence = mondrian_core::EffectId::new().into();
    let mut other_receipt = receipt.clone();
    other_receipt.preparation.occurrence_id = other_occurrence;
    let mut other_layer = EffectProcessorFeedbackBatch::new();
    other_layer.push(other_receipt).unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, first_layer.iter());
    origins.observe_layer(other_projection, other_layer.iter());
    origins.observe_layer(other_projection, auxiliary.iter());
    first_layer.append(other_layer).unwrap();
    first_layer.append(auxiliary).unwrap();

    let origin =
        crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback).unwrap();
    let frame = (*frame).with_native_frame_origins(origins.retain_unique(&first_layer));
    drop(state);
    assert!(host.presented_native_effect_frame(occurrence).is_none());

    let presentation = host.viewer_presentation_geometry(1.0).unwrap().presentation;
    assert!(matches!(
        host.set_external_viewer_frame(&frame, "native-origin-output", presentation),
        FramePresentationDisposition::Presented(_)
    ));
    assert_eq!(host.presented_native_effect_frame(occurrence), Some(origin));
    let theme = mondrian_ui_theme::current_theme();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());

    host.app_state.borrow_mut().select_effect_by_id(clip_id, effect_id).unwrap();
    host.update_selected_openfx_overlay(&theme, 1.0);
    let binding = &host.openfx_overlay_selection.as_ref().unwrap().binding;
    assert_eq!(binding.occurrence, occurrence);
    assert_eq!(binding.texture_key, "native-origin-output");

    host.app_state.borrow_mut().clear_selection();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert_eq!(
        host.presented_openfx_layer_projection(occurrence),
        Some(projection)
    );
    assert_eq!(
        host.presented_openfx_layer_projection(other_occurrence),
        Some(other_projection)
    );
    let viewport = mondrian_ui_widgets::ViewerPresentationGeometry {
        canvas_rect: Rect::new(
            -5.0,
            -10.0,
            frame.width as f32 * 2.0,
            frame.height as f32 * 4.0,
        ),
        visible_rect: Rect::new(0.0, 0.0, 9.0, 14.0),
        presentation,
    };
    let layer_point = [8.0, 4.0];
    assert_eq!(
        projection.map_sampled_point(layer_point, viewport),
        Some([17.0, 54.0])
    );
    assert_eq!(
        other_projection.map_sampled_point(layer_point, viewport),
        Some([35.0, 62.0])
    );
    assert!(host
        .presented_native_effect_frame(mondrian_core::EffectId::new().into())
        .is_none());

    let visible = host.window_preview_state.borrow().clone();
    let wrong_texture = ViewerExternalTextureFrame::new_spatial(
        "other-artifact",
        frame.width,
        frame.height,
        presentation,
    )
    .unwrap();
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(wrong_texture),
    ));
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    host.window_preview_state.replace(visible);

    host.app_state.borrow_mut().seek(5).unwrap();
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    assert_eq!(
        host.set_external_viewer_frame(&frame, "late-native-origin-output", presentation),
        FramePresentationDisposition::LostAuthority
    );
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    assert!(
        host.clear_external_viewer_frame_for_artifact(&frame.output_key, "native-origin-output")
    );
    assert!(host.presented_native_effect_frame(occurrence).is_none());
}
