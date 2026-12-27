use super::*;
use crate::app::AppState;
use mondrian_core::automation::{Keyframe, KeyframeInterpolation, PropertyMutation};
use mondrian_core::BezierHandleSide;
use mondrian_ui_core::tree::WidgetTreeView;
use mondrian_ui_core::types::{KeyCode, Modifiers, MouseButton, Point, Rect};
use mondrian_ui_core::UiEvent;
use mondrian_ui_events::EventRouter;
use std::cell::RefCell;

fn temporal_curve_fixture(
    seed_keys: bool,
) -> (AppState, SelectedClipRef, InspectorCurveModel, KeyframeId) {
    let mut clip = mondrian_timeline::Clip::new_basic_title(
        "Handles",
        "Arial",
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .expect("clip");
    let clip_id = clip.id;
    let mut key = Keyframe::linear(
        TimelineTime::new(1, 2).expect("middle"),
        PropertyValue::Float(0.5),
    );
    key.interp_in = KeyframeInterpolation::Bezier(mondrian_core::ExactBezierHandle {
        time_offset: TimelineTime::new(-1, 6).expect("incoming"),
        value_offset: -0.1,
    });
    key.interp_out = KeyframeInterpolation::Bezier(mondrian_core::ExactBezierHandle {
        time_offset: TimelineTime::new(1, 6).expect("outgoing"),
        value_offset: 0.1,
    });
    key.temporal_flags.continuous = true;
    let key_id = key.id;
    for seeded in [
        Keyframe::linear(TimelineTime::ZERO, PropertyValue::Float(0.25)),
        key,
        Keyframe::linear(TimelineTime::ONE, PropertyValue::Float(0.75)),
    ]
    .into_iter()
    .filter(|_| seed_keys)
    {
        clip.transform
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.to_owned(),
                keyframe: seeded,
            })
            .expect("seed canonical curve");
    }
    let mut sequence = mondrian_timeline::Sequence::new("Handles");
    let selection = SelectedClipRef {
        track_id: sequence.video_tracks[0].id,
        is_video_track: true,
        clip_id,
    };
    sequence.video_tracks[0].add_clip(clip).expect("clip");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.select_clip_by_id(clip_id).expect("current Inspector target");
    let before = state.active_sequence().expect("sequence").clone();
    let model = opacity_curve_model_for_clip(
        before.find_clip(clip_id).expect("clip"),
        state.active_sequence().expect("sequence").time_base(),
        before.find_clip(clip_id).expect("clip").clip_time_in,
    )
    .expect("model");
    (state, selection, model, key_id)
}

#[test]
fn focused_numeric_curve_copy_uses_complete_local_selection() {
    use mondrian_ui_core::shortcut::ShortcutBinding;
    use mondrian_ui_core::FocusManager;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (mut state, selection, model, _) = temporal_curve_fixture(true);
    let localizer = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
    let before = state.active_sequence().expect("before").clone();
    let generation = state.project_author_generation();
    let history = state.authoring_history().expect("history").diagnostics();
    let expected_ids = model.keys.iter().filter_map(|key| key.keyframe_id).collect::<Vec<_>>();
    let mut editor = numeric_curve_editor(
        &localizer,
        Some(ParameterCurveGestureTarget::Clip {
            channel_index: 0,
            clip_id: selection.clip_id,
            parameter: model.property.clone(),
        }),
        model,
        true,
        None,
        move |model, edit| inspector_curve_edit_action(Some(selection), model, edit),
        |_, _, _| None,
    );
    editor.layout(Rect::new(0.0, 0.0, 480.0, 160.0));
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut router = EventRouter::new(editor.id());
    router
        .shortcut_manager_mut()
        .register_global(ShortcutBinding::ctrl(KeyCode::C), Action::Copy);
    for event in [
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
    ] {
        router.route(event, &mut WidgetTreeView::new(&mut editor), &dispatch);
        for action in actions.borrow_mut().drain(..) {
            state.dispatch_action(action).expect("selection action");
        }
    }
    assert_eq!(
        editor.selected_keyframe_ids(),
        expected_ids,
        "actual focused curve selection"
    );
    assert_eq!(router.focus_manager().focused_widget(), Some(editor.id()));
    router.route(
        UiEvent::KeyDown { key: KeyCode::C, modifiers: Modifiers::ctrl() },
        &mut WidgetTreeView::new(&mut editor),
        &dispatch,
    );
    let copy_actions = actions.borrow_mut().drain(..).collect::<Vec<_>>();
    assert!(
        !copy_actions.is_empty(),
        "Copy must produce an actual product request"
    );
    for action in copy_actions {
        state.dispatch_action(action).expect("focused Copy");
    }
    assert_eq!(
        state.active_clipboard_kind(),
        Some(crate::app::AppClipboardKind::AnimationKeyframes),
        "the focused key selection must not fall through to copying the Clip",
    );
    assert!(state
        .active_sequence()
        .expect("unchanged")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(
        state.authoring_history().expect("history").diagnostics(),
        history
    );
    let clipboard_source =
        before.find_clip(selection.clip_id).expect("source").intrinsic_parameter_bag();
    let property = clipboard_source.property(Transform2D::OPACITY_PATH).expect("source curve");
    let original_keys = expected_ids
        .iter()
        .map(|id| property.keyframe_by_id(*id).expect("source key"))
        .collect::<Vec<_>>();
    router
        .shortcut_manager_mut()
        .register_global(ShortcutBinding::ctrl(KeyCode::V), Action::Paste);
    router.route(
        UiEvent::KeyDown {
            key: KeyCode::V,
            modifiers: Modifiers { meta: true, ..Modifiers::none() },
        },
        &mut WidgetTreeView::new(&mut editor),
        &dispatch,
    );
    let paste_actions = actions.borrow_mut().drain(..).collect::<Vec<_>>();
    assert_eq!(
        paste_actions.len(),
        1,
        "Cmd+V is owned by the focused curve without a global binding"
    );
    let paste = paste_actions[0].clone();
    let seq_id = state.active_sequence().expect("sequence").id;
    state.active_sequence_mut_uncommitted().expect("test sequence").video_tracks[0].is_locked =
        true;
    assert!(
        state.dispatch_action(paste.clone()).is_err(),
        "late Track lock refuses the complete paste"
    );
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(
        state.authoring_history().expect("history").diagnostics(),
        history
    );
    state.active_sequence_mut_uncommitted().expect("test sequence").video_tracks[0].is_locked =
        false;
    state.dispatch_action(paste).expect("focused Paste");
    assert_eq!(state.active_sequence().expect("sequence").id, seq_id);
    assert_eq!(state.project_author_generation(), generation + 1);
    let pasted = state.active_sequence().expect("pasted").clone();
    let bag = pasted.find_clip(selection.clip_id).expect("clip").intrinsic_parameter_bag();
    let property = bag.property(Transform2D::OPACITY_PATH).expect("pasted property");
    let new_selection = state.selected_animation_keyframes_for_clip(selection.clip_id);
    assert_eq!(new_selection.len(), original_keys.len());
    for original in &original_keys {
        let id = new_selection
            .iter()
            .find(|entry| {
                property
                    .keyframe_by_id(entry.keyframe_id)
                    .is_some_and(|key| key.time == original.time)
            })
            .expect("pasted time")
            .keyframe_id;
        let key = property.keyframe_by_id(id).expect("pasted key");
        assert!(!expected_ids.contains(&id), "fresh author key identities");
        assert_eq!(key.time, original.time);
        assert_eq!(key.value, original.value);
        assert_eq!(key.temporal_flags, original.temporal_flags);
        assert_eq!(key.interp_in, original.interp_in);
        assert_eq!(key.interp_out, original.interp_out);
    }
    assert!(state.undo_timeline().expect("one Undo"));
    assert!(state
        .active_sequence()
        .expect("undone")
        .author_state_eq_ignoring_revision(&before));
    assert!(
        !state.can_undo_action(),
        "Copy and selection created no additional history"
    );
    let directory = tempfile::tempdir().expect("archives");
    let undone_path = directory.path().join("曲线剪贴板撤销🙂.mdp");
    state.save_project_file_as(undone_path.clone()).expect("save undone");
    assert!(state.can_redo_action(), "save retains live Redo");
    {
        let mut reopened = AppState::new();
        reopened.open_project_file(undone_path).expect("fresh undone");
        assert!(reopened
            .active_sequence()
            .expect("undone reopen")
            .author_state_eq_ignoring_revision(&before));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        assert_eq!(
            reopened.active_clipboard_kind(),
            None,
            "clipboard is transient"
        );
    }
    assert!(state.redo_timeline().expect("Redo"));
    assert!(state
        .active_sequence()
        .expect("redone")
        .author_state_eq_ignoring_revision(&pasted));
    let path = directory.path().join("曲线剪贴板重做🙂.mdp");
    state.save_project_file_as(path.clone()).expect("save edited");
    let mut reopened = AppState::new();
    reopened.open_project_file(path).expect("fresh edited");
    assert!(reopened
        .active_sequence()
        .expect("edited reopen")
        .author_state_eq_ignoring_revision(&pasted));
    assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
    assert_eq!(reopened.active_clipboard_kind(), None);
}

#[test]
fn temporal_insert_draft_never_paints_another_keys_controls() {
    use mondrian_core::Color;
    use mondrian_ui_core::{DrawCommandEncoder, PaintContext};
    use mondrian_ui_theme::ThemePreset;
    #[derive(Default)]
    struct Lines(Vec<(Point, Point, Color)>);
    impl DrawCommandEncoder for Lines {
        fn push_clip(&mut self, _: Rect) {}
        fn pop_clip(&mut self) {}
        fn draw_rect(&mut self, _: Rect, _: Color, _: f32) {}
        fn draw_line(&mut self, start: Point, end: Point, _: f32, color: Color) {
            self.0.push((start, end, color));
        }
        fn draw_text(&mut self, _: &str, _: f32, _: Point, _: Color) {}
        fn push_translate(&mut self, _: glam::Vec2) {}
        fn pop_transform(&mut self) {}
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (mut state, selection, model, key_id) = temporal_curve_fixture(true);
    let clip_id = selection.clip_id;
    let before = state.active_sequence().expect("before").clone();
    let localizer = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
    let mut editor = numeric_curve_editor(
        &localizer,
        Some(ParameterCurveGestureTarget::Clip {
            clip_id,
            parameter: model.property.clone(),
            channel_index: 0,
        }),
        model.clone(),
        true,
        None,
        move |model, edit| inspector_curve_edit_action(Some(selection), model, edit),
        |_, _, _| None,
    );
    editor.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
    let plot = editor
        .as_any()
        .and_then(|any| any.downcast_ref::<CurveEditor>())
        .expect("curve")
        .plot_bounds();
    let screen = |point: CurvePoint| {
        Point::new(
            plot.x + point.x * plot.width,
            plot.y + ((1.0 - point.y) * f64::from(plot.height)) as f32,
        )
    };
    let mut router = EventRouter::new(editor.id());
    let actions = RefCell::new(Vec::new());
    let route =
        |editor: &mut CurveEditor, router: &mut EventRouter, state: &mut AppState, event| {
            let dispatch = |action| actions.borrow_mut().push(action);
            router.route(event, &mut WidgetTreeView::new(editor), &dispatch);
            for action in actions.borrow_mut().drain(..) {
                state.dispatch_action(action).expect("real author action");
            }
        };
    let inserted = screen(CurvePoint::new(0.25, 0.7));
    route(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::MouseDown {
            position: inserted,
            button: MouseButton::Left,
            modifiers: Modifiers::ctrl(),
        },
    );
    assert!(editor.has_active_pointer_interaction());
    assert_eq!(editor.selected_index(), Some(1));
    let bag = state
        .active_sequence()
        .expect("sequence")
        .find_clip(clip_id)
        .expect("clip")
        .intrinsic_parameter_bag();
    let property = bag.property_by_address(&model.property).expect("property").1;
    let new_key = property.channels()[0]
        .keyframes()
        .iter()
        .find(|key| key.time == TimelineTime::new(1, 4).expect("insert time"))
        .expect("live canonical inserted key");
    assert_ne!(new_key.id, key_id);
    assert!(
        property
            .channel_keyframe_controls(0)
            .all(|control| control.keyframe_id != new_key.id),
        "this linear inserted key has no canonical controls"
    );
    let theme = ThemePreset::Dark.build();
    let mut lines = Lines::default();
    editor.paint(&mut PaintContext {
        encoder: &mut lines,
        theme: &theme,
        clip_rect: Rect::new(0.0, 0.0, 220.0, 104.0),
        pixels_per_point: 1.0,
    });
    assert!(
        lines.0.iter().all(|(_, _, color)| *color != theme.colors.muted_foreground),
        "selected inserted key must not inherit the previous index owners controls"
    );
    route(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
    );
    assert_eq!(
        state
            .active_sequence()
            .expect("restored")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag(),
        before.find_clip(clip_id).expect("before").intrinsic_parameter_bag()
    );
    assert!(!state.can_undo_action());
}

fn fixture_curve_editor(selection: SelectedClipRef, model: &InspectorCurveModel) -> CurveEditor {
    let localizer = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
    let mut editor = numeric_curve_editor(
        &localizer,
        Some(ParameterCurveGestureTarget::Clip {
            channel_index: 0,
            clip_id: selection.clip_id,
            parameter: model.property.clone(),
        }),
        model.clone(),
        true,
        None,
        move |model, edit| inspector_curve_edit_action(Some(selection), model, edit),
        |_, _, _| None,
    );
    editor.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
    editor
}

fn route_temporal(
    editor: &mut dyn Widget,
    router: &mut EventRouter,
    state: &mut AppState,
    event: UiEvent,
) {
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    router.route(event, &mut WidgetTreeView::new(editor), &dispatch);
    for action in actions.borrow_mut().drain(..) {
        state.dispatch_action(action).expect("real author action");
    }
}

#[test]
fn zoomed_temporal_pointer_edits_and_frame_nudge_share_author_history() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (mut state, selection, model, id) = temporal_curve_fixture(true);
    let original = state.active_sequence().expect("before").clone();
    let mut editor = fixture_curve_editor(selection, &model);
    let plot = editor
        .as_any()
        .and_then(|any| any.downcast_ref::<CurveEditor>())
        .expect("curve")
        .plot_bounds();
    let mut router = EventRouter::new(editor.id());
    let center = Point::new(plot.x + plot.width * 0.5, plot.y + plot.height * 0.5);
    for event in [
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        UiEvent::MouseWheel {
            position: center,
            delta: -20.0,
            modifiers: Modifiers::ctrl(),
        },
        UiEvent::MouseWheel {
            position: center,
            delta: -20.0,
            modifiers: Modifiers { shift: true, ..Modifiers::ctrl() },
        },
        UiEvent::MouseDown {
            position: center,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(
                plot.x + plot.width * 0.6,
                plot.y + plot.height * (32.0 / 84.0),
            ),
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseWheel {
            position: center,
            delta: -100.0,
            modifiers: Modifiers::ctrl(),
        },
        UiEvent::MouseUp {
            position: Point::new(
                plot.x + plot.width * 0.6,
                plot.y + plot.height * (32.0 / 84.0),
            ),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        route_temporal(&mut editor, &mut router, &mut state, event);
    }
    assert!(router.captured().is_none());
    let key = |state: &AppState| {
        state
            .active_sequence()
            .expect("sequence")
            .find_clip(selection.clip_id)
            .expect("clip")
            .intrinsic_parameter_bag()
            .property(Transform2D::OPACITY_PATH)
            .expect("opacity")
            .keyframe_by_id(id)
            .expect("key")
            .clone()
    };
    let pointer = key(&state);
    assert!(
        (pointer.time.to_f64() - (0.5 + 0.1 * (-0.2_f64).exp())).abs() < 0.000001,
        "zoomed pixels lower to author time"
    );
    assert!(
        (pointer.value.as_f64().expect("value") - (0.5 + 10.0 / 84.0 * (-0.2_f64).exp())).abs()
            < 0.000001,
        "zoomed pixels lower to author value"
    );
    route_temporal(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::KeyDown { key: KeyCode::Right, modifiers: Modifiers::none() },
    );
    let nudged = key(&state);
    assert_eq!(
        nudged.time,
        pointer.time.checked_add(model.frame_time_step).expect("exact frame")
    );
    assert_eq!(nudged.value, pointer.value);
    let accepted = state.active_sequence().expect("accepted").clone();
    assert!(state.undo_timeline().expect("Undo frame"));
    assert_eq!(key(&state), pointer);
    assert!(state.undo_timeline().expect("Undo pointer"));
    assert!(state
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
    assert!(!state.can_undo_action());
    assert!(state.redo_timeline().expect("Redo pointer"));
    assert!(state.redo_timeline().expect("Redo frame"));
    assert!(state
        .active_sequence()
        .expect("redo")
        .author_state_eq_ignoring_revision(&accepted));
}

#[test]
fn temporal_multiselection_deletes_atomically_retains_current_sample_and_undoes_once() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for selection_mode in 0..3 {
        let (mut state, selection, _, _) = temporal_curve_fixture(true);
        let original = state.active_sequence().expect("before").clone();
        let time = TimelineTime::new(3, 8).expect("current exact owner time");
        let model = opacity_curve_model_for_clip(
            original.find_clip(selection.clip_id).expect("clip"),
            original.time_base(),
            time,
        )
        .expect("current model");
        assert_eq!(model.author_time, time);
        let retained = model.curve_source.evaluate(time);
        let ids = model.keys.iter().filter_map(|key| key.keyframe_id).collect::<Vec<_>>();
        let mut editor = fixture_curve_editor(selection, &model);
        let mut router = EventRouter::new(editor.id());
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
        );
        if selection_mode != 0 {
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown {
                    key: KeyCode::A,
                    modifiers: if selection_mode == 1 {
                        Modifiers::ctrl()
                    } else {
                        Modifiers { meta: true, ..Modifiers::none() }
                    },
                },
            );
        } else {
            for point in model.keys.iter().map(|key| key.point) {
                let position = editor.point_position(point);
                route_temporal(
                    &mut editor,
                    &mut router,
                    &mut state,
                    UiEvent::MouseDown {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::shift(),
                    },
                );
                route_temporal(
                    &mut editor,
                    &mut router,
                    &mut state,
                    UiEvent::MouseUp {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::shift(),
                    },
                );
            }
        }
        assert_eq!(editor.selected_keyframe_ids(), ids);
        assert!(router.captured().is_none());
        assert!(!state.can_undo_action(), "selection is not an author edit");
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::KeyDown { key: KeyCode::Delete, modifiers: Modifiers::none() },
        );
        let accepted = state.active_sequence().expect("deleted").clone();
        let bag = accepted.find_clip(selection.clip_id).expect("clip").intrinsic_parameter_bag();
        let property = bag.property(Transform2D::OPACITY_PATH).expect("opacity");
        assert!(!property.is_enabled());
        assert_eq!(property.evaluate(time), retained);
        assert_eq!(property.evaluate(TimelineTime::ZERO), retained);
        assert_eq!(
            editor.points().len(),
            2,
            "canonical virtual boundaries restored"
        );
        assert!(editor.points().iter().all(|point| Some(point.y) == retained.as_numeric_f64()));
        assert!(editor.selected_keyframe_ids().is_empty());
        assert!(state.undo_timeline().expect("one Undo"));
        assert!(state
            .active_sequence()
            .expect("undone")
            .author_state_eq_ignoring_revision(&original));
        assert!(
            !state.can_undo_action(),
            "the set must create exactly one history entry"
        );
        assert!(state.redo_timeline().expect("one Redo"));
        assert!(state
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&accepted));
    }
}

#[test]
fn temporal_keyboard_time_nudge_uses_the_exact_sequence_frame_grid() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for rate in [
        mondrian_core::Rational::new(30, 1),
        mondrian_core::Rational::new(30_000, 1001),
        mondrian_core::Rational::new(24_000, 1001),
    ] {
        let (mut state, selection, _model, id) = temporal_curve_fixture(true);
        state.active_sequence_mut_uncommitted().expect("fixture").settings.frame_rate = rate;
        let model = opacity_curve_model_for_clip(
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip"),
            state.active_sequence().expect("sequence").time_base(),
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .clip_time_in,
        )
        .expect("rate-bound model");
        let frame = TimelineTime::from_frame_position(mondrian_core::FramePosition::new(
            1,
            state.active_sequence().expect("sequence").time_base(),
        ))
        .expect("exact frame");
        let mut editor = fixture_curve_editor(selection, &model);
        let mut router = EventRouter::new(editor.id());
        for (key, modifiers) in [
            (KeyCode::Tab, Modifiers::none()),
            (KeyCode::Home, Modifiers::none()),
            (KeyCode::Right, Modifiers::ctrl()),
            (KeyCode::Right, Modifiers::none()),
        ] {
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown { key, modifiers },
            );
        }
        let bag = state
            .active_sequence()
            .expect("after")
            .find_clip(selection.clip_id)
            .expect("clip")
            .intrinsic_parameter_bag();
        let key = bag
            .property(Transform2D::OPACITY_PATH)
            .expect("opacity")
            .keyframe_by_id(id)
            .expect("stable key");
        assert_eq!(
            key.time,
            TimelineTime::new(1, 2).expect("origin").checked_add(frame).expect("one frame"),
            "one arrow is one exact sequence frame at {rate:?}"
        );
        assert_eq!(key.value, PropertyValue::Float(0.5));
        for (direction, modifiers, frames) in [
            (KeyCode::Right, Modifiers::none(), 2),
            (KeyCode::Left, Modifiers::shift(), -3),
        ] {
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown { key: direction, modifiers },
            );
            let expected = TimelineTime::new(1, 2)
                .expect("origin")
                .checked_add(
                    frame.checked_scale(TimeScale::new(frames, 1).expect("steps")).expect("delta"),
                )
                .expect("time");
            let bag = state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .intrinsic_parameter_bag();
            let changed = bag
                .property(Transform2D::OPACITY_PATH)
                .expect("opacity")
                .keyframe_by_id(id)
                .expect("same key");
            assert_eq!(changed.time, expected);
            assert_eq!(changed.value, PropertyValue::Float(0.5));
            let point = editor.points()[editor.selected_index().expect("selection")];
            assert_eq!(
                point.x,
                expected.to_f64() as f32,
                "canonical marker follows each author move"
            );
        }
        for _ in 0..3 {
            assert!(state.undo_timeline().expect("Undo"));
        }
        assert!(!state.can_undo_action());
        for _ in 0..3 {
            assert!(state.redo_timeline().expect("Redo"));
        }
        assert!(!state.can_redo_action());
    }
}

#[test]
fn temporal_keyboard_only_selection_and_handle_edits_are_exact_and_reversible() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (mut state, selection, model, id) = temporal_curve_fixture(true);
    let before = state.active_sequence().expect("before").clone();
    let mut editor = fixture_curve_editor(selection, &model);
    let mut router = EventRouter::new(editor.id());
    for (key, modifiers) in [
        (KeyCode::Tab, Modifiers::none()),
        (KeyCode::Home, Modifiers::none()),
        (KeyCode::Right, Modifiers::ctrl()),
        (KeyCode::Right, Modifiers { alt: true, ..Modifiers::none() }),
    ] {
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::KeyDown { key, modifiers },
        );
    }
    assert_eq!(
        router.focused(),
        Some(editor.id()),
        "Tab reaches the curve without mouse input"
    );
    assert_eq!(
        editor.point_target(editor.selected_index().expect("selected point")),
        Some(CurvePointTarget::Keyframe(id))
    );
    assert!(
        !state.can_undo_action(),
        "selection creates no author history"
    );
    assert!(state
        .active_sequence()
        .expect("selection only")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(
        editor.accessibility().expect("a11y").name.as_deref(),
        Some("Curve editor")
    );
    route_temporal(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
    );
    let handle_edited = state.active_sequence().expect("handle edit").clone();
    let bag = handle_edited
        .find_clip(selection.clip_id)
        .expect("clip")
        .intrinsic_parameter_bag();
    let property = bag.property(Transform2D::OPACITY_PATH).expect("opacity");
    let key = property.keyframe_by_id(id).expect("same key");
    assert_eq!(key.time, TimelineTime::new(1, 2).expect("time"));
    assert_eq!(key.value, PropertyValue::Float(0.5));
    let outgoing = property
        .channel_keyframe_handle(0, id, BezierHandleSide::Outgoing)
        .expect("outgoing");
    let incoming = property
        .channel_keyframe_handle(0, id, BezierHandleSide::Incoming)
        .expect("incoming");
    assert_eq!(
        outgoing.time_offset,
        TimelineTime::new(1, 6).expect("unchanged handle time")
    );
    assert!(outgoing.value_offset > 0.1);
    assert!(
        (incoming.value_offset + outgoing.value_offset).abs() < 1e-6,
        "continuous partner remains constrained"
    );
    route_temporal(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::KeyDown {
            key: KeyCode::Up,
            modifiers: Modifiers { alt: true, ..Modifiers::none() },
        },
    );
    assert!(state
        .active_sequence()
        .expect("selection only")
        .author_state_eq_ignoring_revision(&handle_edited));
    route_temporal(
        &mut editor,
        &mut router,
        &mut state,
        UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
    );
    let point_edited = state.active_sequence().expect("point edit").clone();
    assert!(!point_edited.author_state_eq_ignoring_revision(&handle_edited));
    assert!(state.undo_timeline().expect("Undo point"));
    assert!(state
        .active_sequence()
        .expect("Undo point state")
        .author_state_eq_ignoring_revision(&handle_edited));
    assert!(state.undo_timeline().expect("Undo handle"));
    assert!(state
        .active_sequence()
        .expect("Undo handle state")
        .author_state_eq_ignoring_revision(&before));
    assert!(!state.can_undo_action());
    assert!(state.redo_timeline().expect("Redo handle"));
    assert!(state.redo_timeline().expect("Redo point"));
    assert!(state
        .active_sequence()
        .expect("Redo state")
        .author_state_eq_ignoring_revision(&point_edited));
}

#[test]
fn temporal_structural_edits_keep_following_keyboard_author_ids_and_two_undo_steps() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for insertion in [true, false] {
        let (mut state, selection, model, _) = temporal_curve_fixture(true);
        let before = state.active_sequence().expect("before").clone();
        let mut editor = fixture_curve_editor(selection, &model);
        let mut router = EventRouter::new(editor.id());
        let plot = editor
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let point = if insertion {
            CurvePoint::new(0.25, 0.7)
        } else {
            model.keys[1].point
        };
        let position = Point::new(
            plot.x + point.x * plot.width,
            plot.y + ((1.0 - point.y) * f64::from(plot.height)) as f32,
        );
        for event in [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: if insertion {
                    Modifiers::ctrl()
                } else {
                    Modifiers::none()
                },
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            route_temporal(&mut editor, &mut router, &mut state, event);
        }
        if !insertion {
            assert!(!state.can_undo_action(), "selection cannot author history");
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown { key: KeyCode::Delete, modifiers: Modifiers::none() },
            );
        }
        let CurvePointTarget::Keyframe(id) = editor
            .point_target(editor.selected_index().expect("selection"))
            .expect("target")
        else {
            panic!("selected canonical key");
        };
        if !insertion {
            assert_eq!(Some(id), model.keys[2].keyframe_id);
        }
        let property = |state: &AppState| {
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .intrinsic_parameter_bag()
                .property_by_address(&model.property)
                .expect("property")
                .1
                .clone()
        };
        let structural = property(&state);
        let original_key = structural.keyframe_by_id(id).expect("stable survivor");
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::KeyDown {
                key: if insertion {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                },
                modifiers: Modifiers::none(),
            },
        );
        let edited = property(&state);
        let changed_key = edited.keyframe_by_id(id).expect("same author identity");
        assert_eq!(
            changed_key.time, original_key.time,
            "value nudge preserves exact time"
        );
        assert_ne!(changed_key.value, original_key.value);
        for key in structural.channels()[0].keyframes().iter().filter(|key| key.id != id) {
            assert_eq!(
                edited.keyframe_by_id(key.id).expect("untouched key"),
                structural.keyframe_by_id(key.id).expect("before")
            );
        }
        assert!(state.undo_timeline().expect("undo keyboard nudge"));
        assert_eq!(property(&state), structural);
        assert!(state.undo_timeline().expect("undo structural edit"));
        assert_eq!(
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .intrinsic_parameter_bag(),
            before.find_clip(selection.clip_id).expect("before").intrinsic_parameter_bag()
        );
        assert!(!state.can_undo_action(), "exactly two history entries");
        assert!(state.redo_timeline().expect("redo structural edit"));
        assert!(state.redo_timeline().expect("redo keyboard nudge"));
        assert_eq!(property(&state), edited);
    }
}

#[test]
fn temporal_virtual_boundary_return_to_origin_leaves_no_author_key_or_history() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for move_away in [false, true] {
        let (mut state, selection, model, _) = temporal_curve_fixture(false);
        let before = state.active_sequence().expect("before").clone();
        assert!(model.keys.iter().all(|key| key.keyframe_id.is_none()));
        let mut editor = fixture_curve_editor(selection, &model);
        let plot = editor
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let mut router = EventRouter::new(editor.id());
        let point = model.keys[0].point;
        let origin = Point::new(
            plot.x + point.x * plot.width,
            plot.y + ((1.0 - point.y) * f64::from(plot.height)) as f32,
        );
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::MouseDown {
                position: origin,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        );
        if move_away {
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::MouseMove {
                    position: Point::new(origin.x, origin.y + 12.0),
                    modifiers: Modifiers::none(),
                },
            );
            assert!(!state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .intrinsic_parameter_bag()
                .property_by_address(&model.property)
                .expect("property")
                .1
                .channels()[0]
                .keyframes()
                .is_empty());
            route_temporal(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::MouseMove { position: origin, modifiers: Modifiers::none() },
            );
        }
        route_temporal(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::MouseUp {
                position: origin,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        );
        assert_eq!(
            editor.point_target(0),
            Some(CurvePointTarget::VirtualBoundary(
                mondrian_ui_widgets::CurveBoundary::Start
            ))
        );
        assert!(!editor.has_active_pointer_interaction());
        assert_eq!(
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(selection.clip_id)
                .expect("clip")
                .intrinsic_parameter_bag(),
            before.find_clip(selection.clip_id).expect("before").intrinsic_parameter_bag()
        );
        assert!(!state.can_undo_action());
    }
}

#[test]
fn temporal_audio_group_pointer_refusal_return_cancel_and_saved_redo_use_one_history() {
    use crate::app_ui::audio_automation::{
        project_audio_automation, sequence_automation_viewport, AudioAutomationTimeContext,
    };
    use mondrian_core::ExactAutomationKeyframe;
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for interpolation in [
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ] {
        let mut sequence = mondrian_timeline::Sequence::new("Audio pointer group");
        let target = AudioAutomationTarget::ChannelFader {
            owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
        };
        let mut ids = Vec::new();
        for (numerator, value) in [(1, -24.0), (2, -18.0), (4, -12.0)] {
            let keyframe = ExactAutomationKeyframe::linear(
                TimelineTime::new(numerator, 5).expect("time"),
                value,
            );
            ids.push(keyframe.id);
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                },
            )
            .expect("seed");
        }
        apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: target.clone(),
                edit: AudioAutomationEdit::SetInterpolations {
                    keyframe_ids: ids.clone(),
                    interpolation,
                },
            },
        )
        .expect("constraints");
        let viewport = sequence_automation_viewport(&sequence).expect("viewport");
        let context = AudioAutomationTimeContext::at_sequence_time(&sequence, TimelineTime::ZERO);
        let model =
            project_audio_automation(&sequence, target.clone(), viewport, context).expect("model");
        let original = sequence.clone();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let history = state.authoring_history().expect("history").diagnostics();
        let localizer =
            Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
        let mut widget = audio_automation_curve_control(&model, &localizer);
        widget.layout(Rect::new(0.0, 0.0, 600.0, 220.0));
        let editor = widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("editor");
        let positions = [
            editor.point_position(editor.points()[1]),
            editor.point_position(editor.points()[2]),
        ];
        let plot = editor.plot_bounds();
        let mut router = EventRouter::new(widget.id());
        for position in positions {
            for event in [
                UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::shift(),
                },
                UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::shift(),
                },
            ] {
                route_temporal(widget.as_mut(), &mut router, &mut state, event);
            }
        }
        let start = positions[0];
        let accepted_point = Point::new(start.x + plot.width * 0.1, start.y - 5.0);
        let collision_point = Point::new(start.x + plot.width * 0.4, start.y - 5.0);
        let source = model.source_curve.clone();
        let mut accepted = None;
        for event in [
            UiEvent::MouseDown {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: accepted_point,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: accepted_point,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: collision_point,
                modifiers: Modifiers::none(),
            },
        ] {
            route_temporal(widget.as_mut(), &mut router, &mut state, event);
            let current = state.active_sequence().expect("draft");
            let curve = inspect_audio_automation(current, &target)
                .expect("curve")
                .curve()
                .expect("keys")
                .clone();
            if router.captured().is_some() && curve != source {
                if let Some(expected) = &accepted {
                    assert_eq!(
                        &curve, expected,
                        "repeat and rejected collision preserve last accepted joint draft"
                    );
                } else {
                    accepted = Some(curve.clone());
                }
                let time_delta =
                    curve.keyframes[0].time.checked_sub(source.keyframes[0].time).expect("delta");
                let value_delta = curve.keyframes[0].value - source.keyframes[0].value;
                assert!(time_delta > TimelineTime::ZERO && value_delta > 0.0);
                assert_eq!(
                    curve.keyframes[1]
                        .time
                        .checked_sub(source.keyframes[1].time)
                        .expect("second delta"),
                    time_delta
                );
                assert!(
                    (curve.keyframes[1].value - source.keyframes[1].value - value_delta).abs()
                        < 1e-9
                );
                assert_eq!(curve.keyframes[2].time, source.keyframes[2].time);
                assert_eq!(curve.keyframes[2].value, source.keyframes[2].value);
            }
            let draft_history = state.authoring_history().expect("draft history").diagnostics();
            let pending_count = usize::from(curve != source);
            assert_eq!(draft_history.pending_entries, pending_count);
            assert_eq!(
                draft_history.undo_entries,
                history.undo_entries + pending_count
            );
            assert_eq!(draft_history.retained_bytes, history.retained_bytes);
            assert!(draft_history.pending_retained_bytes <= draft_history.budget.max_pending_bytes);
            assert_eq!(
                draft_history.branch_discarded_entries,
                history.branch_discarded_entries
            );
            assert_eq!(
                widget
                    .as_any()
                    .and_then(|any| any.downcast_ref::<CurveEditor>())
                    .expect("selection")
                    .selected_keyframe_ids(),
                ids[..2]
            );
        }
        assert!(accepted.is_some(), "actual group moved");
        for event in [
            UiEvent::MouseMove { position: start, modifiers: Modifiers::none() },
            UiEvent::MouseUp {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            route_temporal(widget.as_mut(), &mut router, &mut state, event);
        }
        assert!(state
            .active_sequence()
            .expect("returned source")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(
            state.authoring_history().expect("no history").diagnostics(),
            history
        );
        assert!(router.captured().is_none());
        for event in [
            UiEvent::MouseDown {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: accepted_point,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: accepted_point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            route_temporal(widget.as_mut(), &mut router, &mut state, event);
        }
        let committed = state.active_sequence().expect("committed").clone();
        assert_eq!(
            inspect_audio_automation(&committed, &target).expect("committed target").curve(),
            accepted.as_ref()
        );
        assert_eq!(
            state.authoring_history().expect("one entry").diagnostics().undo_entries,
            history.undo_entries + 1
        );
        assert!(state.undo_timeline().expect("Undo"));
        assert!(state
            .active_sequence()
            .expect("undone")
            .author_state_eq_ignoring_revision(&original));
        let undo_history = state.authoring_history().expect("live Redo").diagnostics();
        let directory = tempfile::tempdir().expect("archives");
        let undone_path = directory.path().join("音频组撤销🙂.mdp");
        state.save_project_file_as(undone_path.clone()).expect("save Undo");
        assert_eq!(
            state.authoring_history().expect("saved live Redo").diagnostics(),
            undo_history
        );
        assert!(state.redo_timeline().expect("Redo"));
        assert!(state
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&committed));
        let committed_path = directory.path().join("音频组重做🙂.mdp");
        state.save_project_file_as(committed_path.clone()).expect("save Redo");
        drop(widget);
        drop(state);
        for (path, expected) in [(undone_path, original), (committed_path, committed)] {
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh reopen");
            assert!(reopened
                .active_sequence()
                .expect("archive author state")
                .author_state_eq_ignoring_revision(&expected));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        }
    }
}

#[test]
fn temporal_audio_selection_uses_owner_context_is_one_undo_and_survives_reopen() {
    use crate::app_ui::audio_automation::{
        component_automation_viewport, processing_scope_automation_viewport,
        project_audio_automation, AudioAutomationTimeContext,
    };
    use mondrian_core::{
        AssetId, AudioSourceComponentId, AuthoringTimeDomain, DomainTime, ExactAutomationKeyframe,
    };
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioComponentAddress,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for scope in [false, true] {
        let mut sequence = mondrian_timeline::Sequence::new("Audio selection acceptance");
        let track_id = sequence.audio_tracks[0].id;
        let clip = Clip::new(
            AssetId::new(),
            TimelineTime::new(10, 1).expect("placement"),
            TimelineTime::ONE,
        )
        .expect("clip");
        sequence
            .add_media_audio_clip(track_id, clip, AudioSourceComponentId::primary())
            .expect("audio clip");
        let clip = &mut sequence.audio_tracks[0].clips[0];
        let edit = &mut clip.audio_components[0];
        edit.local_time_in = TimelineTime::new(2, 1).expect("component origin");
        edit.processing.scope_in = TimelineTime::new(7, 1).expect("Scope origin");
        let address = AudioComponentAddress { track_id, clip_id: clip.id, edit_id: edit.id };
        let scope_id = edit.processing.scope_id;
        let target = if scope {
            AudioAutomationTarget::ProcessingScopeInputGain { scope_id }
        } else {
            AudioAutomationTarget::ComponentVolume { track_id, clip_id: clip.id, edit_id: edit.id }
        };
        let origin = if scope {
            edit.processing.scope_in
        } else {
            edit.local_time_in
        };
        let mut ids = Vec::new();
        for (offset, value) in [
            (TimelineTime::ZERO, -24.0),
            (TimelineTime::new(1, 2).expect("middle"), -6.0),
            (TimelineTime::ONE, -18.0),
        ] {
            let keyframe = ExactAutomationKeyframe::linear(
                origin.checked_add(offset).expect("author time"),
                value,
            );
            ids.push(keyframe.id);
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                },
            )
            .expect("canonical seed");
        }
        let context = AudioAutomationTimeContext {
            sequence_time: DomainTime::new(
                AuthoringTimeDomain::Sequence(sequence.id),
                TimelineTime::new(41, 4).expect("live time"),
            ),
            scope_occurrence: scope.then_some(address),
        };
        let viewport = if scope {
            processing_scope_automation_viewport(&sequence, scope_id).expect("Scope viewport")
        } else {
            component_automation_viewport(address.edit_id, origin, TimelineTime::ONE)
                .expect("component viewport")
        };
        let model =
            project_audio_automation(&sequence, target.clone(), viewport, context).expect("model");
        let author_time = origin
            .checked_add(TimelineTime::new(1, 4).expect("offset"))
            .expect("exact current time");
        assert_eq!(
            model.current_author_time.as_ref().expect("current owner").time,
            author_time
        );
        let retained = model.source_curve.evaluate(author_time).expect("original sample");
        let original = sequence.clone();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let localizer =
            Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
        let mut widget = audio_automation_curve_control(&model, &localizer);
        widget.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let mut router = EventRouter::new(widget.id());
        for event in [
            UiEvent::KeyDown { key: KeyCode::Tab, modifiers: Modifiers::none() },
            UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
        ] {
            route_temporal(widget.as_mut(), &mut router, &mut state, event);
        }
        assert_eq!(
            widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve")
                .selected_keyframe_ids(),
            ids
        );
        assert!(!state.can_undo_action());
        route_temporal(
            widget.as_mut(),
            &mut router,
            &mut state,
            UiEvent::KeyDown { key: KeyCode::Delete, modifiers: Modifiers::none() },
        );
        let accepted = state.active_sequence().expect("accepted").clone();
        let inspection = inspect_audio_automation(&accepted, &target).expect("inspection");
        assert!(inspection.curve().is_none());
        assert_eq!(inspection.default_value(), retained);
        let editor = widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve");
        assert_eq!(editor.points().len(), 2);
        assert!(editor.selected_keyframe_ids().is_empty());
        assert!(state.undo_timeline().expect("one Undo"));
        assert!(state
            .active_sequence()
            .expect("undone")
            .author_state_eq_ignoring_revision(&original));
        assert!(!state.can_undo_action());
        assert!(state.redo_timeline().expect("one Redo"));
        assert!(state
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&accepted));
        let directory = tempfile::tempdir().expect("archives");
        let path = directory.path().join("音频整组删除🙂.mdp");
        state.save_project_file_as(path.clone()).expect("save audio selection");
        let mut reopened = AppState::new();
        reopened.open_project_file(path).expect("fresh reopen");
        assert!(reopened
            .active_sequence()
            .expect("reopened")
            .author_state_eq_ignoring_revision(&accepted));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
        drop(reopened);
    }
}

#[test]
fn temporal_audio_boundary_preview_matches_owner_and_retains_history() {
    use crate::app_ui::audio_automation::{project_audio_automation, AudioAutomationViewport};
    use mondrian_core::{AuthoringTimeDomain, ExactAutomationKeyframe, ExactAutomationTangentMode};
    use mondrian_timeline::{
        apply_audio_automation_edit, AudioAutomationEdit, AudioAutomationEditRequest,
        AudioAutomationTarget, AudioChannelStripOwner,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for mode in [
        ExactAutomationTangentMode::Auto,
        ExactAutomationTangentMode::Continuous,
    ] {
        for at_end in [false, true] {
            let mut sequence = mondrian_timeline::Sequence::new("Audio boundary authoring");
            let target = AudioAutomationTarget::ChannelFader {
                owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
            };
            let viewport = AudioAutomationViewport {
                domain: AuthoringTimeDomain::Sequence(sequence.id),
                range: TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                    .expect("range"),
            };
            let soft = project_audio_automation(
                &sequence,
                target.clone(),
                viewport,
                crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                    &sequence,
                    sequence.playhead,
                ),
            )
            .expect("default axis")
            .value_axis
            .soft_range();
            let middle_value = soft.min * 0.5 + soft.max * 0.5;
            let mut middle_id = None;
            for (index, time) in [
                TimelineTime::new(1, 4).expect("first"),
                TimelineTime::new(1, 2).expect("middle"),
                TimelineTime::new(3, 4).expect("last"),
            ]
            .into_iter()
            .enumerate()
            {
                let mut keyframe =
                    ExactAutomationKeyframe::linear(time, middle_value + index as f64 - 1.0);
                keyframe.interpolation_to_next =
                    mondrian_core::AutomationSegmentInterpolation::Bezier;
                if index == 1 {
                    middle_id = Some(keyframe.id);
                    keyframe.tangent_mode = mode;
                    keyframe.in_handle = Some(mondrian_core::ExactBezierHandle {
                        time_offset: TimelineTime::new(-1, 12).expect("in"),
                        value_offset: -0.5,
                    });
                    keyframe.out_handle = Some(mondrian_core::ExactBezierHandle {
                        time_offset: TimelineTime::new(1, 12).expect("out"),
                        value_offset: 0.5,
                    });
                }
                apply_audio_automation_edit(
                    &mut sequence,
                    &AudioAutomationEditRequest {
                        target: target.clone(),
                        edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                    },
                )
                .expect("seed");
            }
            let id = middle_id.expect("middle identity");
            let original = sequence.clone();
            let model = project_audio_automation(
                &sequence,
                target.clone(),
                viewport,
                crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                    &sequence,
                    sequence.playhead,
                ),
            )
            .expect("model");
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let localizer =
                Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
            let mut widget = audio_automation_curve_control(&model, &localizer);
            widget.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
            let plot = widget
                .as_any()
                .and_then(|any| any.downcast_ref::<CurveEditor>())
                .expect("curve")
                .plot_bounds();
            let mut router = EventRouter::new(widget.id());
            let center = Point::new(plot.x + plot.width * 0.5, plot.y + plot.height * 0.5);
            route_temporal(
                widget.as_mut(),
                &mut router,
                &mut state,
                UiEvent::MouseDown {
                    position: center,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            );
            let boundary = Point::new(
                plot.x + if at_end { plot.width } else { 0.0 },
                plot.y + plot.height * 0.5,
            );
            for position in [boundary, center, boundary] {
                route_temporal(
                    widget.as_mut(),
                    &mut router,
                    &mut state,
                    UiEvent::MouseMove { position, modifiers: Modifiers::none() },
                );
                let projected = project_audio_automation(
                    state.active_sequence().expect("draft"),
                    target.clone(),
                    viewport,
                    crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                        state.active_sequence().expect("draft"),
                        state.active_sequence().expect("draft").playhead,
                    ),
                )
                .expect("canonical projection");
                let curve = widget
                    .as_any()
                    .and_then(|any| any.downcast_ref::<CurveEditor>())
                    .expect("widget");
                assert_eq!(curve.points(), projected.points());
                let displayed = (0..curve.points().len())
                    .filter_map(|index| match curve.point_target(index) {
                        Some(CurvePointTarget::Keyframe(id)) => Some(id),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    displayed,
                    projected
                        .keys
                        .iter()
                        .filter_map(|key| key.keyframe.as_ref().map(|key| key.id))
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    curve.point_target(curve.selected_index().expect("selection")),
                    Some(CurvePointTarget::Keyframe(id))
                );
                assert!(widget.has_active_pointer_interaction());
            }
            route_temporal(
                widget.as_mut(),
                &mut router,
                &mut state,
                UiEvent::MouseUp {
                    position: boundary,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            );
            let committed = state.active_sequence().expect("committed").clone();
            assert!(state.undo_timeline().expect("single Undo"));
            assert!(state
                .active_sequence()
                .expect("Undo")
                .author_state_eq_ignoring_revision(&original));
            assert!(!state.can_undo_action());
            assert!(state.redo_timeline().expect("Redo"));
            assert!(state
                .active_sequence()
                .expect("Redo")
                .author_state_eq_ignoring_revision(&committed));
        }
    }
}

#[test]
fn sidechain_gain_panel_gesture_cancel_commit_and_keyboard_history() {
    use crate::app_ui::audio_automation::AudioAutomationTimeContext;
    use crate::app_ui::audio_processor_rack::project_audio_processor_rack;
    use mondrian_timeline::audio::{
        AudioChannelStripOutputPort, AudioProcessorInstance, AudioProcessorSidechainRoute,
        AudioRouteSource, BUILTIN_GAIN_DEFINITION_ID,
    };
    use mondrian_timeline::{
        AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for processing_scope in [false, true] {
        for locale in [
            crate::app_ui::localization::AppUiLocale::EnUs,
            crate::app_ui::localization::AppUiLocale::ZhCn,
            crate::app_ui::localization::AppUiLocale::Pseudo,
        ] {
            let localizer = Localizer::new(locale).expect("catalog");
            let mut sequence = mondrian_timeline::Sequence::new("侧链曲线 🙂");
            let processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
            let processor_id = processor.id;
            let mut time_context =
                AudioAutomationTimeContext::at_sequence_time(&sequence, TimelineTime::ZERO);
            let (address, source_track_id) = if processing_scope {
                let main_track_id = sequence.audio_tracks[0].id;
                sequence
                    .add_media_audio_clip(
                        main_track_id,
                        mondrian_timeline::Clip::new(
                            mondrian_core::AssetId::new(),
                            TimelineTime::ZERO,
                            TimelineTime::ONE,
                        )
                        .expect("Scope clip"),
                        mondrian_core::AudioSourceComponentId::primary(),
                    )
                    .expect("Scope occurrence");
                let clip = &mut sequence.audio_tracks[0].clips[0];
                let edit = &mut clip.audio_components[0];
                edit.processing.scope_in = TimelineTime::new(5, 1).expect("Scope offset");
                let scope_id = edit.processing.scope_id;
                time_context.scope_occurrence = Some(mondrian_timeline::AudioComponentAddress {
                    track_id: main_track_id,
                    clip_id: clip.id,
                    edit_id: edit.id,
                });
                sequence
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .push(processor);
                let detector_id = sequence.add_audio_track();
                (
                    AudioProcessorRackAddress::ProcessingScope { scope_id },
                    detector_id,
                )
            } else {
                sequence.audio_program.outputs[0].strip.pre_fader.processors.push(processor);
                (
                    AudioProcessorRackAddress::ChannelStrip {
                        owner: AudioChannelStripOwner::ProgramOutput {
                            output_id: sequence.audio_program.outputs[0].id,
                        },
                        rack: AudioChannelStripRack::PreFader,
                    },
                    sequence.audio_tracks[0].id,
                )
            };
            let route = AudioProcessorSidechainRoute::new(
                AudioRouteSource::Track {
                    track_id: source_track_id,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                processor_id,
                "offline.detector",
            );
            let route_id = route.id;
            sequence.audio_program.sidechain_routes.push(route);
            mondrian_timeline::inspect_audio_route_candidates(&sequence)
                .expect("causal author graph");
            let rack = project_audio_processor_rack(&sequence, address, &localizer, time_context);
            let mut panel = with_audio_processor_rack_sections(
                PropertyPanel::new("Rack"),
                &[rack],
                true,
                &localizer,
            );
            let index = (0..panel.child_count())
                .rev()
                .find(|index| {
                    panel
                        .child(*index)
                        .and_then(Widget::as_any)
                        .is_some_and(|any| any.is::<CurveEditor>())
                })
                .expect("sidechain gain curve exposed in actual panel");
            let editor = panel.child_mut(index).expect("curve widget");
            editor.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
            let plot = editor
                .as_any()
                .expect("type")
                .downcast_ref::<CurveEditor>()
                .expect("curve")
                .plot_bounds();
            let position = Point::new(plot.x + plot.width * 0.25, plot.y + plot.height * 0.5);
            let original = sequence.clone();
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let mut router = EventRouter::new(editor.id());
            let down = UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::ctrl(),
            };
            route_temporal(editor, &mut router, &mut state, down.clone());
            route_temporal(
                editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            );
            assert!(state
                .active_sequence()
                .expect("cancelled")
                .author_state_eq_ignoring_revision(&original));
            assert!(!state.can_undo_action());
            route_temporal(editor, &mut router, &mut state, down);
            route_temporal(
                editor,
                &mut router,
                &mut state,
                UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            );
            let committed = state.active_sequence().expect("commit").clone();
            let route = committed
                .audio_program
                .sidechain_routes
                .iter()
                .find(|route| route.id == route_id)
                .expect("retained route");
            let key = route
                .gain_automation
                .as_ref()
                .expect("route gain curve")
                .keyframes
                .iter()
                .find(|key| key.time == TimelineTime::new(1, 4).expect("exact time"))
                .expect("inserted key");
            let key_id = key.id;
            route_temporal(
                editor,
                &mut router,
                &mut state,
                UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
            );
            let edited = state.active_sequence().expect("nudge").clone();
            let edited_key = edited.audio_program.sidechain_routes[0]
                .gain_automation
                .as_ref()
                .expect("curve")
                .keyframes
                .iter()
                .find(|key| key.id == key_id)
                .expect("stable ID");
            assert_eq!(edited_key.time, key.time);
            assert_ne!(edited_key.value, key.value);
            assert!(state.undo_timeline().expect("undo nudge"));
            assert!(state
                .active_sequence()
                .expect("restored")
                .author_state_eq_ignoring_revision(&committed));
            assert!(state.undo_timeline().expect("undo insert"));
            assert!(state
                .active_sequence()
                .expect("original")
                .author_state_eq_ignoring_revision(&original));
            assert!(!state.can_undo_action());
            assert!(state.redo_timeline().expect("redo insert"));
            assert!(state.redo_timeline().expect("redo nudge"));
            assert!(state
                .active_sequence()
                .expect("edited")
                .author_state_eq_ignoring_revision(&edited));
        }
    }
}

#[test]
fn temporal_audio_insert_then_keyboard_edit_retains_id_and_reversible_history() {
    use crate::app_ui::audio_automation::{project_audio_automation, AudioAutomationViewport};
    use mondrian_core::{AuthoringTimeDomain, ExactAutomationKeyframe};
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut sequence = mondrian_timeline::Sequence::new("Audio structural edits");
    let target = AudioAutomationTarget::ChannelFader {
        owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
    };
    for (time, value) in [
        (TimelineTime::ZERO, -15.0),
        (TimelineTime::new(1, 2).expect("middle"), -12.0),
        (TimelineTime::ONE, -9.0),
    ] {
        apply_audio_automation_edit(
            &mut sequence,
            &AudioAutomationEditRequest {
                target: target.clone(),
                edit: AudioAutomationEdit::UpsertKeyframe {
                    keyframe: ExactAutomationKeyframe::linear(time, value),
                },
            },
        )
        .expect("seed author curve");
    }
    let viewport = AudioAutomationViewport {
        domain: AuthoringTimeDomain::Sequence(sequence.id),
        range: TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).expect("range"),
    };
    let model = project_audio_automation(
        &sequence,
        target.clone(),
        viewport,
        crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
            &sequence,
            sequence.playhead,
        ),
    )
    .expect("model");
    let before = inspect_audio_automation(&sequence, &target)
        .expect("before")
        .curve()
        .expect("curve")
        .clone();
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    let localizer = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
    let mut editor = audio_automation_curve_control(&model, &localizer);
    editor.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
    let plot = editor
        .as_any()
        .and_then(|any| any.downcast_ref::<CurveEditor>())
        .expect("curve")
        .plot_bounds();
    let mut router = EventRouter::new(editor.id());
    let position = Point::new(plot.x + plot.width * 0.25, plot.y + plot.height * 0.5);
    for event in [
        UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::ctrl(),
        },
        UiEvent::MouseUp {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        route_temporal(editor.as_mut(), &mut router, &mut state, event);
    }
    let curve = |state: &AppState| {
        inspect_audio_automation(state.active_sequence().expect("sequence"), &target)
            .expect("inspect")
            .curve()
            .expect("curve")
            .clone()
    };
    let structural = curve(&state);
    let inserted = structural
        .keyframes
        .iter()
        .find(|key| key.time == TimelineTime::new(1, 4).expect("insert"))
        .expect("canonical insertion");
    let widget = editor
        .as_any()
        .expect("widget type")
        .downcast_ref::<CurveEditor>()
        .expect("curve editor");
    assert_eq!(
        widget.point_target(1),
        Some(CurvePointTarget::Keyframe(inserted.id))
    );
    route_temporal(
        editor.as_mut(),
        &mut router,
        &mut state,
        UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
    );
    let edited = curve(&state);
    let changed = edited
        .keyframes
        .iter()
        .find(|key| key.id == inserted.id)
        .expect("same new identity");
    assert_eq!(changed.time, inserted.time);
    assert_ne!(changed.value, inserted.value);
    for key in structural.keyframes.iter().filter(|key| key.id != inserted.id) {
        assert_eq!(
            edited.keyframes.iter().find(|candidate| candidate.id == key.id),
            Some(key)
        );
    }
    assert!(state.undo_timeline().expect("undo nudge"));
    assert_eq!(curve(&state), structural);
    assert!(state.undo_timeline().expect("undo insertion"));
    assert_eq!(curve(&state), before);
    assert!(!state.can_undo_action());
    assert!(state.redo_timeline().expect("redo insertion"));
    assert!(state.redo_timeline().expect("redo nudge"));
    assert_eq!(curve(&state), edited);
}

#[test]
fn temporal_control_projection_preserves_real_boundaries_and_virtual_anchor_indices() {
    let mut clip = mondrian_timeline::Clip::new_basic_title(
        "Visible keys",
        "Arial",
        TimelineTime::ZERO,
        TimelineTime::new(1, 2).expect("duration"),
    )
    .expect("clip");
    clip.clip_time_in = TimelineTime::new(1, 4).expect("in");
    let mut identities = Vec::new();
    for (index, interpolation) in [
        InterpolationType::Linear,
        InterpolationType::Hold,
        InterpolationType::Bezier,
        InterpolationType::Linear,
        InterpolationType::Linear,
    ]
    .into_iter()
    .enumerate()
    {
        let key = Keyframe::from_preset(
            TimelineTime::new(index as i64, 4).expect("time"),
            PropertyValue::Float(index as f32 / 4.0),
            interpolation,
        );
        identities.push(key.id);
        clip.transform
            .apply_property_mutation(PropertyMutation::SetKeyframe {
                path: Transform2D::OPACITY_PATH.to_owned(),
                keyframe: key,
            })
            .expect("real author key");
    }
    let model = opacity_curve_model_for_clip(
        &clip,
        mondrian_core::Rational::new(1, 30),
        clip.clip_time_in,
    )
    .expect("model");
    assert_eq!(
        model.keys.iter().map(|key| key.keyframe_id).collect::<Vec<_>>(),
        identities[1..4].iter().copied().map(Some).collect::<Vec<_>>()
    );
    assert_eq!(
        model.keys.iter().map(|key| key.point.x).collect::<Vec<_>>(),
        vec![0.0, 0.5, 1.0]
    );
    assert_eq!(
        model.keys.iter().map(|key| key.interpolation).collect::<Vec<_>>(),
        vec![
            Some(InterpolationType::Hold),
            Some(InterpolationType::Bezier),
            Some(InterpolationType::Linear)
        ]
    );
    let controls = numeric_tangents(&model, &model.curve_source);
    assert_eq!(controls.len(), 1);
    assert_eq!(Some(controls[0].keyframe_id), model.keys[1].keyframe_id);
    assert_eq!(controls[0].side, BezierHandleSide::Outgoing);
    assert_eq!(controls[0].point.x, 2.0 / 3.0);
    let before = clip.clone();
    clip.clip_time_in = TimelineTime::new(3, 10).expect("inner in");
    clip.duration = TimelineTime::new(2, 5).expect("inner span");
    let model = opacity_curve_model_for_clip(
        &clip,
        mondrian_core::Rational::new(1, 30),
        clip.clip_time_in,
    )
    .expect("inner model");
    assert_eq!(
        model.keys.iter().map(|key| key.keyframe_id).collect::<Vec<_>>(),
        vec![None, Some(identities[2]), None]
    );
    assert_eq!(
        model.keys.iter().map(|key| key.point.x).collect::<Vec<_>>(),
        vec![0.0, 0.5, 1.0]
    );
    let controls = numeric_tangents(&model, &model.curve_source);
    assert_eq!(controls.len(), 1);
    assert_eq!(Some(controls[0].keyframe_id), model.keys[1].keyframe_id);
    assert_eq!(
        clip.transform, before.transform,
        "viewport changes preserve all outside author keys"
    );
}

#[test]
fn temporal_value_projection_retains_legal_values_beyond_soft_range() {
    use mondrian_core::automation::{
        AnimatedProperty, ParameterInvalidValuePolicy, ParameterNumericContract,
        ParameterNumericRange, ParameterUnit, PropertyDescriptor,
    };
    let mut contract =
        ParameterNumericContract::closed(-2.0, 2.0, None, ParameterInvalidValuePolicy::Reject)
            .expect("hard range");
    contract.soft_range = ParameterNumericRange::new(0.0, 1.0).expect("soft display");
    let mut property = AnimatedProperty::from_descriptor(
        PropertyDescriptor::new("test.temporal.author", "Value", PropertyValue::Double(1.5))
            .with_animatable(true)
            .with_numeric_contract(ParameterUnit::Unitless, contract),
    );
    property.set_animation_enabled(true);
    let clip = mondrian_timeline::Clip::new_basic_title(
        "Curve",
        "Arial",
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .expect("owner");
    let model = numeric_curve_model_for_property(
        &property,
        &clip,
        mondrian_core::Rational::new(1, 30),
        clip.clip_time_in,
    )
    .expect("real model");
    assert_eq!(
        model.keys[0].point.y, 1.5,
        "legal author value must not be clamped to the soft display boundary"
    );
    assert!(
        model.display_points.iter().all(|point| point.y == 1.5),
        "canonical samples retain the actual author value"
    );
}

#[test]
#[ignore = "performance smoke for actual visual/audio temporal control projection"]
fn temporal_handle_large_curve_projection_smoke() {
    use crate::app_ui::audio_automation::{
        project_audio_automation, AudioAutomationCurveKeyModel, AudioAutomationViewport,
    };
    use mondrian_core::{
        AuthoringTimeDomain, AutomationSegmentInterpolation, ExactAutomationKeyframe,
    };
    use mondrian_timeline::{AudioAutomationTarget, AudioChannelStripOwner};
    use std::time::Instant;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for count in [1024usize, 4096, 16384] {
        let clip = mondrian_timeline::Clip::new_basic_title(
            "Projection",
            "Arial",
            TimelineTime::ZERO,
            TimelineTime::ONE,
        )
        .expect("clip");
        let bag = clip.transform.to_property_bag();
        let mut encoded =
            serde_json::to_value(bag.property(Transform2D::OPACITY_PATH).expect("property"))
                .expect("property fixture");
        let keys = (0..count)
            .map(|index| {
                Keyframe::from_preset(
                    TimelineTime::new(index as i64, (count - 1) as i64).expect("time"),
                    mondrian_core::automation::AnimationChannelValue::Number(0.5),
                    InterpolationType::Bezier,
                )
            })
            .collect::<Vec<_>>();
        encoded["channels"][0]["keyframes"] = serde_json::to_value(&keys).expect("keys");
        encoded["animation_enabled"] = serde_json::Value::Bool(true);
        let property: mondrian_core::AnimatedProperty =
            serde_json::from_value(encoded).expect("canonical fixture");
        property.validate().expect("valid author fixture");
        let model_start = Instant::now();
        let visual = numeric_curve_model_for_property(
            &property,
            &clip,
            mondrian_core::Rational::new(1, 30),
            clip.clip_time_in,
        )
        .expect("actual visual model");
        println!(
            "{}",
            serde_json::json!({"domain":"visual_model","keys":count,"nanoseconds":model_start.elapsed().as_nanos(),"projected_keys":visual.keys.len()})
        );
        assert_eq!(visual.keys.len(), count);
        let sequence = mondrian_timeline::Sequence::new("Projection");
        let mut audio = project_audio_automation(
            &sequence,
            AudioAutomationTarget::ChannelFader {
                owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
            },
            AudioAutomationViewport {
                domain: AuthoringTimeDomain::Sequence(sequence.id),
                range: mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                    .expect("range"),
            },
            crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                &sequence,
                sequence.playhead,
            ),
        )
        .expect("actual audio model");
        let audio_keys = keys
            .iter()
            .map(|key| {
                let mut audio_key = ExactAutomationKeyframe::linear(key.time, 0.5);
                audio_key.interpolation_to_next = AutomationSegmentInterpolation::Bezier;
                audio_key
            })
            .collect::<Vec<_>>();
        audio.source_curve.keyframes = audio_keys.clone().into();
        audio.source_curve.validate().expect("valid audio curve");
        audio.keys = audio_keys
            .into_iter()
            .map(|key| AudioAutomationCurveKeyModel {
                point: CurvePoint::new(key.time.to_f64() as f32, 0.5),
                keyframe: Some(key),
            })
            .collect();
        for domain in ["visual", "audio"] {
            let start = Instant::now();
            let tangents = if domain == "visual" {
                numeric_tangents(std::hint::black_box(&visual), &property)
            } else {
                std::hint::black_box(&audio).tangents()
            };
            let elapsed = start.elapsed().as_nanos();
            assert_eq!(tangents.len(), 2 * (count - 1));
            assert!(tangents.iter().all(|control| control.point.y == 0.5));
            assert!(tangents
                .iter()
                .all(|control| control.point.x >= 0.0 && control.point.x <= 1.0));
            println!(
                "{}",
                serde_json::json!({"domain":domain,"keys":count,"nanoseconds":elapsed,"controls":tangents.len()})
            );
            std::hint::black_box(tangents);
        }
    }
}

#[test]
fn temporal_audio_handles_route_into_one_reversible_author_gesture() {
    use crate::app_ui::audio_automation::{project_audio_automation, AudioAutomationViewport};
    use mondrian_core::{
        AuthoringTimeDomain, AutomationSegmentInterpolation, ExactAutomationKeyframe,
        ExactAutomationTangentMode,
    };
    use mondrian_timeline::{
        apply_audio_automation_edit, inspect_audio_automation, AudioAutomationEdit,
        AudioAutomationEditRequest, AudioAutomationTarget, AudioChannelStripOwner,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for terminal in 0..3 {
        let mut sequence = mondrian_timeline::Sequence::new("Audio handles");
        let target = AudioAutomationTarget::ChannelFader {
            owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
        };
        let mut first = ExactAutomationKeyframe::linear(TimelineTime::ZERO, -15.0);
        first.interpolation_to_next = AutomationSegmentInterpolation::Bezier;
        let last = ExactAutomationKeyframe::linear(TimelineTime::ONE, -9.0);
        let mut middle =
            ExactAutomationKeyframe::linear(TimelineTime::new(1, 2).expect("middle"), -12.0);
        middle.interpolation_to_next = AutomationSegmentInterpolation::Bezier;
        middle.tangent_mode = ExactAutomationTangentMode::Continuous;
        middle.in_handle = Some(mondrian_core::ExactBezierHandle {
            time_offset: TimelineTime::new(-1, 6).expect("incoming"),
            value_offset: -1.0,
        });
        middle.out_handle = Some(mondrian_core::ExactBezierHandle {
            time_offset: TimelineTime::new(1, 6).expect("outgoing"),
            value_offset: 1.0,
        });
        let key_id = middle.id;
        for keyframe in [first, last, middle] {
            apply_audio_automation_edit(
                &mut sequence,
                &AudioAutomationEditRequest {
                    target: target.clone(),
                    edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
                },
            )
            .expect("seed exact curve");
        }
        let viewport = AudioAutomationViewport {
            domain: AuthoringTimeDomain::Sequence(sequence.id),
            range: TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).expect("range"),
        };
        let model = project_audio_automation(
            &sequence,
            target.clone(),
            viewport,
            crate::app_ui::audio_automation::AudioAutomationTimeContext::at_sequence_time(
                &sequence,
                sequence.playhead,
            ),
        )
        .expect("actual audio projection");
        let index = model
            .keys
            .iter()
            .position(|key| key.keyframe.as_ref().is_some_and(|key| key.id == key_id))
            .expect("stable key");
        let tangent = model
            .tangents()
            .into_iter()
            .find(|tangent| {
                tangent.keyframe_id == key_id && tangent.side == BezierHandleSide::Outgoing
            })
            .expect("outgoing");
        let before = sequence.clone();
        let original = model.source_curve.clone();
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let locale =
            Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
        let mut widget = audio_automation_curve_control(&model, &locale);
        widget.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = widget
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |point: CurvePoint| {
            Point::new(
                plot.x + plot.width * point.x,
                (f64::from(plot.y)
                    + f64::from(plot.height)
                        * (1.0
                            - model
                                .value_axis
                                .soft_range()
                                .normalized_position(point.y)
                                .expect("initial audio view coordinate"))) as f32,
            )
        };
        let mut router = EventRouter::new(widget.id());
        let actions = RefCell::new(Vec::new());
        let route =
            |widget: &mut dyn Widget, router: &mut EventRouter, state: &mut AppState, event| {
                let dispatch = |action| actions.borrow_mut().push(action);
                router.route(event, &mut WidgetTreeView::new(widget), &dispatch);
                for action in actions.borrow_mut().drain(..) {
                    state.dispatch_action(action).expect("actual audio author action");
                }
            };
        let owner = screen(model.keys[index].point);
        for event in [
            UiEvent::MouseDown {
                position: owner,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: owner,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            route(widget.as_mut(), &mut router, &mut state, event);
        }
        let start = screen(tangent.point);
        route(
            widget.as_mut(),
            &mut router,
            &mut state,
            UiEvent::MouseDown {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        );
        assert!(widget.has_active_pointer_interaction());
        let moved = Point::new(start.x, start.y - 6.0);
        route(
            widget.as_mut(),
            &mut router,
            &mut state,
            UiEvent::MouseMove { position: moved, modifiers: Modifiers::none() },
        );
        let inspection =
            inspect_audio_automation(state.active_sequence().expect("sequence"), &target)
                .expect("inspection");
        let curve = inspection.curve().expect("canonical curve");
        curve.validate().expect("continuous constraint");
        let key = curve.keyframes.iter().find(|key| key.id == key_id).expect("stable key");
        assert_eq!(key.time, TimelineTime::new(1, 2).expect("exact key time"));
        assert_eq!(key.value, -12.0);
        assert_eq!(
            curve
                .keyframe_handle(key_id, BezierHandleSide::Outgoing)
                .expect("out")
                .time_offset,
            TimelineTime::new(1, 6).expect("exact unchanged time")
        );
        assert_ne!(
            curve.keyframe_handle(key_id, BezierHandleSide::Incoming),
            original.keyframe_handle(key_id, BezierHandleSide::Incoming)
        );
        if terminal == 2 {
            route(
                widget.as_mut(),
                &mut router,
                &mut state,
                UiEvent::MouseMove { position: start, modifiers: Modifiers::none() },
            );
        }
        let event = if terminal == 1 {
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() }
        } else {
            UiEvent::MouseUp {
                position: moved,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }
        };
        route(widget.as_mut(), &mut router, &mut state, event);
        assert!(!widget.has_active_pointer_interaction());
        if terminal == 0 {
            let after = state.active_sequence().expect("after").clone();
            assert!(state.undo_timeline().expect("undo"));
            assert!(state
                .active_sequence()
                .expect("undo")
                .author_state_eq_ignoring_revision(&before));
            assert!(!state.can_undo_action());
            assert!(state.redo_timeline().expect("redo"));
            assert!(state
                .active_sequence()
                .expect("redo")
                .author_state_eq_ignoring_revision(&after));
        } else {
            assert!(state
                .active_sequence()
                .expect("restored")
                .author_state_eq_ignoring_revision(&before));
            assert!(!state.can_undo_action());
        }
    }
}

#[test]
fn temporal_handles_route_into_one_reversible_author_gesture() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for terminal in 0..4 {
        let (mut state, selection, model, key_id) = temporal_curve_fixture(true);
        let clip_id = selection.clip_id;
        let before = state.active_sequence().expect("before").clone();
        let index = model.keys.iter().position(|key| key.keyframe_id == Some(key_id)).expect("key");
        let tangent = numeric_tangents(&model, &model.curve_source)
            .into_iter()
            .find(|tangent| {
                Some(tangent.keyframe_id) == model.keys[index].keyframe_id
                    && tangent.side == BezierHandleSide::Outgoing
            })
            .expect("actual outgoing control");
        let localizer =
            Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("locale");
        let mut editor = numeric_curve_editor(
            &localizer,
            Some(ParameterCurveGestureTarget::Clip {
                clip_id,
                parameter: model.property.clone(),
                channel_index: 0,
            }),
            model.clone(),
            true,
            None,
            move |model, edit| inspector_curve_edit_action(Some(selection), model, edit),
            |_, _, _| None,
        );
        editor.layout(Rect::new(0.0, 0.0, 220.0, 104.0));
        let plot = editor
            .as_any()
            .and_then(|any| any.downcast_ref::<CurveEditor>())
            .expect("curve")
            .plot_bounds();
        let screen = |point: CurvePoint| {
            Point::new(
                plot.x + point.x * plot.width,
                plot.y + ((1.0 - point.y) * f64::from(plot.height)) as f32,
            )
        };
        let mut router = EventRouter::new(editor.id());
        let actions = RefCell::new(Vec::new());
        let route =
            |editor: &mut CurveEditor, router: &mut EventRouter, state: &mut AppState, event| {
                let dispatch = |action| actions.borrow_mut().push(action);
                router.route(event, &mut WidgetTreeView::new(editor), &dispatch);
                for action in actions.borrow_mut().drain(..) {
                    state.dispatch_action(action).expect("real author action");
                }
            };
        let owner = screen(model.keys[index].point);
        for event in [
            UiEvent::MouseDown {
                position: owner,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: owner,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            route(&mut editor, &mut router, &mut state, event);
        }
        assert!(!state.can_undo_action(), "selecting the key is not an edit");
        let start = screen(tangent.point);
        route(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::MouseDown {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        );
        assert!(editor.has_active_pointer_interaction());
        let moved = Point::new(start.x, start.y - 12.0);
        route(
            &mut editor,
            &mut router,
            &mut state,
            UiEvent::MouseMove { position: moved, modifiers: Modifiers::none() },
        );
        let bag = state
            .active_sequence()
            .expect("sequence")
            .find_clip(clip_id)
            .expect("clip")
            .intrinsic_parameter_bag();
        let property = bag.property_by_address(&model.property).expect("property").1;
        property.validate().expect("continuous constraint admitted");
        let changed_key = property.keyframe_by_id(key_id).expect("stable key");
        let original_key = model.curve_source.keyframe_by_id(key_id).expect("original");
        assert_eq!(changed_key.time, original_key.time);
        assert_eq!(changed_key.value, original_key.value);
        assert!(changed_key.temporal_flags.continuous);
        assert_eq!(
            property
                .channel_keyframe_handle(0, key_id, BezierHandleSide::Outgoing)
                .expect("out")
                .time_offset,
            TimelineTime::new(1, 6).expect("exact unchanged time")
        );
        assert_ne!(
            changed_key.interp_out, original_key.interp_out,
            "real handle action must change outgoing geometry"
        );
        assert_ne!(
            changed_key.interp_in, original_key.interp_in,
            "constrained partner follows the edited slope"
        );
        if terminal == 2 {
            route(
                &mut editor,
                &mut router,
                &mut state,
                UiEvent::MouseMove { position: start, modifiers: Modifiers::none() },
            );
        }
        if terminal == 3 {
            editor.set_enabled(false);
        }
        let event = match terminal {
            1 => UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            3 => UiEvent::MouseMove { position: moved, modifiers: Modifiers::none() },
            _ => UiEvent::MouseUp {
                position: moved,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        };
        route(&mut editor, &mut router, &mut state, event);
        assert!(!editor.has_active_pointer_interaction());
        if terminal == 0 {
            let after = state.active_sequence().expect("after").clone();
            assert!(state.undo_timeline().expect("undo"));
            assert!(state
                .active_sequence()
                .expect("undo state")
                .author_state_eq_ignoring_revision(&before));
            assert!(
                !state.can_undo_action(),
                "one pointer draft is one history entry"
            );
            assert!(state.redo_timeline().expect("redo"));
            assert!(state
                .active_sequence()
                .expect("redo state")
                .author_state_eq_ignoring_revision(&after));
        } else {
            assert!(
                state
                    .active_sequence()
                    .expect("restored")
                    .author_state_eq_ignoring_revision(&before),
                "terminal={terminal}"
            );
            assert!(
                !state.can_undo_action(),
                "cancel or exact origin creates no history"
            );
        }
    }
}
