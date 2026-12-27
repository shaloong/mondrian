//! Real Sequence owner projection and widget events, without native I/O.
use super::tests::{definition, fixture, row, seconds, select_pair};
use super::*;
use crate::app::product_action::{
    VideoTransitionParameterTargetPayload, VideoTransitionSetParameterValuePayload,
};
use crate::app::ui_actions::ParameterValueWrite;
use crate::app_ui::panels::property_panels::{inspector_panel, inspector_property_value_widget};
use crate::app_ui::resource_dialog::{ResourceDraft, ResourceEditorAction};
use mondrian_ui_core::tree::WidgetTreeView;
use mondrian_ui_core::types::{KeyCode, Modifiers, Rect};
use mondrian_ui_core::{UiEvent, Widget};
use mondrian_ui_events::EventRouter;
use std::cell::RefCell;

fn author() -> AppState {
    let (_, name) = definition();
    let (mut state, ids) = fixture();
    select_pair(&mut state, ids[0], ids[1]);
    state.dispatch_action(row(&state, &name).activate_action.unwrap()).unwrap();
    state
}

fn model(state: &AppState) -> InspectorPanelModel {
    InspectorPanelModel::from_app_state(
        state,
        &Localizer::new(AppUiLocale::EnUs).expect("English locale"),
    )
}

fn seek(state: &mut AppState, time: TimelineTime) {
    let rate = state.active_sequence().unwrap().settings.frame_rate;
    let frame = time.to_frame_position(rate, mondrian_core::FrameRounding::Floor).unwrap();
    state.seek(frame.frame).unwrap();
}

fn key(state: &mut AppState, parameter: AnimationParameterAddress) {
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::ToggleCurrentKey(
                VideoTransitionParameterTargetPayload {
                    transition_id: state.selected_video_transition().unwrap().transition_id,
                    parameter,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
}

fn set(state: &mut AppState, parameter: AnimationParameterAddress, value: PropertyValue) {
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::SetParameterValue(
                Box::new(VideoTransitionSetParameterValuePayload {
                    transition_id: state.selected_video_transition().unwrap().transition_id,
                    write: ParameterValueWrite::Value { parameter, value },
                }),
            ))
            .into_external_action(),
        )
        .unwrap();
}

fn button(widget: &dyn Widget, label: &str) -> Option<mondrian_ui_core::WidgetId> {
    if widget.accessibility().is_some_and(|info| info.name.as_deref() == Some(label)) {
        return Some(widget.id());
    }
    (0..widget.child_count()).find_map(|index| button(widget.child(index)?, label))
}

fn activate(widget: &mut dyn Widget, label: &str) -> Vec<mondrian_editor_state::Action> {
    widget.layout(Rect::new(0.0, 0.0, 460.0, 320.0));
    let id = button(widget, label).expect("visible Inspector button");
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut router = EventRouter::new(widget.id());
    router.focus_manager_mut().set_focused_widget(Some(id), None);
    for event in [
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(event, &mut WidgetTreeView::new(widget), &dispatch);
    }
    actions.into_inner()
}

fn curve(widget: &dyn Widget) -> Option<&mondrian_ui_widgets::CurveEditor> {
    if let Some(editor) = widget.as_any().and_then(|any| any.downcast_ref()) {
        return Some(editor);
    }
    (0..widget.child_count()).find_map(|index| curve(widget.child(index)?))
}

fn author_curve() -> (AppState, VideoTransitionId, AnimationParameterAddress) {
    use crate::app::product_action::{
        ClipCurveAuthorPoint, ClipCurveEditPayload, VideoTransitionEditNumericCurvePayload,
    };
    use mondrian_core::automation::AnimationChannelValue;
    let mut state = author();
    let projected = model(&state).video_transition.unwrap();
    let id = projected.transition_id;
    let address = projected.properties.iter().find(|p| p.path == "gain").unwrap().address.clone();
    for (time, value) in [
        (seconds(1), 0.12345678901234568),
        (seconds(4), 0.7654321098765432),
    ] {
        state
            .dispatch_action(
                ProductAction::VideoTransition(VideoTransitionProductAction::EditNumericCurve(
                    Box::new(VideoTransitionEditNumericCurvePayload {
                        transition_id: id,
                        parameter: address.clone(),
                        edit: ClipCurveEditPayload::Upsert {
                            keyframe_id: None,
                            point: ClipCurveAuthorPoint {
                                time,
                                value: AnimationChannelValue::Number(value),
                            },
                        },
                    }),
                ))
                .into_external_action(),
            )
            .unwrap();
    }
    seek(&mut state, seconds(2));
    (state, id, address)
}

#[test]
fn transition_curve_widget_drag_cancel_and_delete_keep_real_owner_and_one_undo() {
    use crate::app::parameter_gesture::{ParameterGestureAction, ParameterGestureEdit};
    use mondrian_ui_core::types::{MouseButton, Point};
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    for cancel in [true, false] {
        let (mut state, id, address) = author_curve();
        let before = state.active_sequence().unwrap().clone();
        let history = state.authoring_history().unwrap().diagnostics().undo_entries;
        let mut panel =
            inspector_panel(&model(&state), &Localizer::new(AppUiLocale::EnUs).unwrap());
        panel.layout(Rect::new(0.0, 0.0, 460.0, 640.0));
        let editor = curve(&panel).expect("actual Transition chart in Inspector");
        let point = editor.point_position(editor.points()[0]);
        let end = Point::new(point.x + editor.plot_bounds().width * 0.1, point.y - 8.0);
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut router = EventRouter::new(panel.id());
        let mut events = vec![
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
        ];
        events.push(if cancel {
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() }
        } else {
            UiEvent::MouseUp {
                position: end,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }
        });
        for event in events {
            router.route(event, &mut WidgetTreeView::new(&mut panel), &dispatch);
        }
        assert!(actions.borrow().iter().any(|action| matches!(
            ParameterGestureAction::decode(action).unwrap(),
            Some(ParameterGestureAction::Update { edit: ParameterGestureEdit::VideoTransitionCurve(ref payload), .. })
                if payload.transition_id == id && payload.parameter == address
        )));
        for action in actions.take() {
            state.dispatch_action(action).unwrap();
        }
        assert_eq!(
            state.authoring_history().unwrap().diagnostics().undo_entries,
            history + usize::from(!cancel)
        );
        if cancel {
            assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
            continue;
        }
        let after = state.active_sequence().unwrap().clone();
        assert!(!after.author_state_eq_ignoring_revision(&before));
        assert!(state.undo_timeline().unwrap());
        assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
        assert!(state.redo_timeline().unwrap());
        assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&after));
        router.route(
            UiEvent::KeyDown { key: KeyCode::Delete, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(&mut panel),
            &dispatch,
        );
        let edits = actions.take();
        assert!(!edits.is_empty());
        for action in edits {
            state.dispatch_action(action).unwrap();
        }
        assert_eq!(
            state.active_sequence().unwrap().video_transitions[0]
                .properties
                .property("gain")
                .unwrap()
                .channel(0)
                .unwrap()
                .keyframes()
                .len(),
            1
        );
        assert!(state.undo_timeline().unwrap());
        assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&after));
    }
}

#[test]
fn transition_curve_without_numeric_display_contract_keeps_unbounded_author_time() {
    use crate::app::product_action::ClipCurveEditPayload;
    use mondrian_core::automation::{
        AnimatedProperty, Keyframe, PropertyDescriptor, PropertyMutation,
    };
    let mut property = AnimatedProperty::from_descriptor(
        PropertyDescriptor::new("unbounded", "Unbounded", PropertyValue::Double(17.0))
            .with_animatable(true),
    );
    for (time, value) in [(seconds(-2), -1000.25), (seconds(9), 2000.5)] {
        property
            .apply_mutation(PropertyMutation::SetKeyframe {
                path: "unbounded".into(),
                keyframe: Keyframe::linear(time, PropertyValue::Double(value)),
            })
            .unwrap();
    }
    let visible = mondrian_core::TimelineTimeRange::new(seconds(-2), seconds(11)).unwrap();
    let chart =
        numeric_curve_model_in_range(&property, visible, None, Rational::FPS_24, seconds(2))
            .unwrap();
    assert!(chart.value_axis.soft_range().min <= -1000.25);
    assert!(chart.value_axis.soft_range().max >= 2000.5);
    assert_eq!(chart.value_axis.hard_range().min, -f64::MAX);
    assert_eq!(chart.value_axis.hard_range().max, f64::MAX);
    assert_eq!(
        chart.keys.iter().filter(|key| key.keyframe_id.is_some()).count(),
        2
    );
    let id = property.channel(0).unwrap().keyframes()[0].id;
    let edit = ClipCurveEditPayload::Move {
        keyframe_id: id,
        time: Some(seconds(-7)),
        value: None,
    };
    let changed =
        crate::app::preview_numeric_curve_edit(&property, chart.time_bounds, 0, &edit).unwrap();
    assert_eq!(changed.keyframe_by_id(id).unwrap().time, seconds(-7));
    assert!(
        crate::app::preview_numeric_curve_edit(&property, Some(visible), 0, &edit).is_err(),
        "Clip bounds still constrain the same shared preparation"
    );
}

#[test]
fn transition_curve_root_menu_clipboard_keeps_owner_with_no_selected_clip() {
    transition_root_clipboard(false);
}

#[test]
fn locked_transition_curve_root_menu_copies_and_refuses_mutation() {
    transition_root_clipboard(true);
}

fn transition_root_clipboard(locked: bool) {
    use crate::app::product_action::CurveClipboardOperation;
    use crate::app_ui::action_queue::PendingUiActions;
    use crate::app_ui::host::AppUiHost;
    use crate::app_ui::preferences_store::AppUiPreferences;
    use mondrian_ui_core::tree::WidgetTree;
    use mondrian_ui_core::types::{MouseButton, Point};
    use mondrian_ui_core::TreeWalker;
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    let (mut state, id, address) = author_curve();
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = locked;
    let before = state.active_sequence().unwrap().clone();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    let directory = tempfile::tempdir().unwrap();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        directory.path().join("preferences.toml"),
    );
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let editor = curve(host.active_root()).expect("real root Inspector curve");
    let curve_id = editor.id();
    let point = editor.point_position(editor.points()[0]);
    let pending = PendingUiActions::default();
    let emitted = RefCell::new(Vec::new());
    let dispatch = |action: mondrian_editor_state::Action| {
        emitted.borrow_mut().push(action.clone());
        pending.push(action);
    };
    let mut router = EventRouter::new(host.active_root().id());
    let route = |event, router: &mut EventRouter, host: &mut AppUiHost| {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &mondrian_platform::NoopPlatformService);
    };
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
    ] {
        route(event, &mut router, &mut host);
    }
    assert_eq!(router.focused(), Some(curve_id));
    let menu = button(host.active_root(), "Edit")
        .or_else(|| button(host.active_root(), "编辑"))
        .expect("Edit menu");
    for command in [KeyCode::C, KeyCode::V, KeyCode::X] {
        TreeWalker::layout(host.active_root_mut(), bounds);
        let menu_bounds = host.root().menu_bar_bounds_for_test();
        let position = {
            let tree = WidgetTreeView::new(host.active_root_mut());
            let menu = tree.get(menu).unwrap();
            (menu_bounds.x.floor() as i32..(menu_bounds.x + menu_bounds.width).ceil() as i32)
                .map(|x| Point::new(x as f32 + 0.5, menu_bounds.center().y))
                .find(|p| menu.hit_test(*p))
                .unwrap()
        };
        for event in [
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
            UiEvent::KeyDown { key: command, modifiers: Modifiers::ctrl() },
        ] {
            route(event, &mut router, &mut host);
        }
        assert!(
            host.app_state().selected_clips().is_empty(),
            "never synthesize a Clip owner"
        );
        if command == KeyCode::C {
            assert!(host
                .app_state()
                .active_sequence()
                .unwrap()
                .author_state_eq_ignoring_revision(&before));
            assert!(host.app_state().has_animation_clipboard());
        }
    }
    let operations: Vec<_> = emitted
        .borrow()
        .iter()
        .filter_map(
            |action| match ProductAction::decode_external(action).unwrap() {
                Some(ProductAction::VideoTransition(
                    VideoTransitionProductAction::CurveClipboard(payload),
                )) => {
                    assert_eq!(payload.transition_id, id);
                    assert_eq!(payload.parameter, address);
                    Some(payload.operation)
                }
                _ => None,
            },
        )
        .collect();
    assert!(
        matches!(operations.first(), Some(CurveClipboardOperation::Copy { keyframe_ids }) if keyframe_ids.len() == 2)
    );
    if locked {
        assert_eq!(
            operations.len(),
            1,
            "disabled edits cannot fall through to generic Clip commands"
        );
        assert_eq!(
            host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
            history
        );
        assert!(host
            .app_state()
            .active_sequence()
            .unwrap()
            .author_state_eq_ignoring_revision(&before));
    } else {
        assert_eq!(operations.len(), 3);
        assert!(matches!(&operations[1], CurveClipboardOperation::Paste {}));
        assert!(
            matches!(&operations[2], CurveClipboardOperation::Cut { keyframe_ids } if keyframe_ids.len() == 2)
        );
        assert!(host
            .app_state()
            .active_sequence()
            .unwrap()
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
            history + 2
        );
        host.with_validation_app_state_mut(|state| {
            assert!(state.undo_timeline().unwrap());
            assert_eq!(
                state.active_sequence().unwrap().video_transitions[0]
                    .properties
                    .property("gain")
                    .unwrap()
                    .channel(0)
                    .unwrap()
                    .keyframes()
                    .len(),
                4
            );
            assert!(state.undo_timeline().unwrap());
            assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
        });
    }
}

#[test]
fn transition_curve_clipboard_crosses_real_clip_clock_without_rounding_or_span_clamp() {
    use crate::app::product_action::{
        ClipCurveClipboardPayload, ClipProductAction, CurveClipboardOperation,
        VideoTransitionCurveClipboardPayload,
    };
    use mondrian_core::automation::{AnimationChannelValue, PropertyMutation};
    let (mut state, id, address) = author_curve();
    // Seed exact rational times and raw channel metadata through the canonical bag.
    let properties =
        &mut state.active_sequence_mut_uncommitted().unwrap().video_transitions[0].properties;
    let keys = properties.property("gain").unwrap().channel(0).unwrap().keyframes().to_vec();
    for (key, time) in keys.iter().zip([
        TimelineTime::new(1, 7).unwrap(),
        TimelineTime::new(5, 7).unwrap(),
    ]) {
        properties.move_keyframe("gain", key.time, time).unwrap();
    }
    let mut raw = properties.property("gain").unwrap().channel(0).unwrap().keyframes()[0].clone();
    raw.temporal_flags.continuous = true;
    raw.interp_out = KeyframeInterpolation::Bezier(mondrian_core::ExactBezierHandle {
        time_offset: TimelineTime::new(1, 21).unwrap(),
        value_offset: 0.012345678901234567,
    });
    properties
        .apply_mutation(PropertyMutation::SetChannelKeyframe {
            path: "gain".into(),
            channel_index: 0,
            keyframe: raw,
        })
        .unwrap();
    let original = properties.property("gain").unwrap().channel(0).unwrap().keyframes().to_vec();
    let transition_action = |operation| {
        ProductAction::VideoTransition(VideoTransitionProductAction::CurveClipboard(Box::new(
            VideoTransitionCurveClipboardPayload {
                transition_id: id,
                parameter: address.clone(),
                operation,
            },
        )))
    };
    state
        .dispatch_action(
            transition_action(CurveClipboardOperation::Copy {
                keyframe_ids: original.iter().map(|key| key.id).collect(),
            })
            .into_external_action(),
        )
        .unwrap();
    let clip_id = state.active_sequence().unwrap().video_tracks[0].clips[1].id;
    state.select_clip_by_id(clip_id).unwrap();
    seek(&mut state, TimelineTime::new(5, 2).unwrap());
    let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    let clip_time = clip
        .clamped_visual_author_time(
            seconds(2).checked_add(TimelineTime::new(1, 2).unwrap()).unwrap(),
        )
        .unwrap();
    assert_ne!(clip_time, state.current_timeline_time().unwrap().unwrap());
    let clip_address = clip
        .intrinsic_parameter_bag()
        .property(Transform2D::OPACITY_PATH)
        .unwrap()
        .address();
    let clip_action = |operation| {
        ProductAction::Clip(ClipProductAction::CurveClipboard(Box::new(
            ClipCurveClipboardPayload {
                channel_index: None,
                clip_id,
                parameter: clip_address.clone(),
                operation,
            },
        )))
    };
    let before = state.active_sequence().unwrap().clone();
    state
        .dispatch_action(clip_action(CurveClipboardOperation::Paste {}).into_external_action())
        .unwrap();
    let bag = state
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .intrinsic_parameter_bag();
    let pasted = bag.property(Transform2D::OPACITY_PATH).unwrap().channel(0).unwrap().keyframes();
    assert_eq!(pasted.len(), original.len());
    for (source, actual) in original.iter().zip(pasted) {
        let mut expected = source.clone();
        expected.id = actual.id;
        expected.time = clip_time
            .checked_add(source.time.checked_sub(original[0].time).unwrap())
            .unwrap();
        assert_ne!(source.id, actual.id);
        assert_eq!(
            actual, &expected,
            "exact channel value, controls and temporal metadata survive Float native projection"
        );
        let AnimationChannelValue::Number(value) = actual.value else {
            panic!("raw scalar");
        };
        assert_eq!(value.to_bits(), source.value.projection().to_bits());
    }
    let pasted_ids = pasted.iter().map(|key| key.id).collect();
    state
        .dispatch_action(
            clip_action(CurveClipboardOperation::Copy { keyframe_ids: pasted_ids })
                .into_external_action(),
        )
        .unwrap();
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
    state.select_video_transition_by_id(id).unwrap();
    seek(&mut state, TimelineTime::new(11, 2).unwrap());
    let destination = state.current_timeline_time().unwrap().unwrap();
    state
        .dispatch_action(
            transition_action(CurveClipboardOperation::Paste {}).into_external_action(),
        )
        .unwrap();
    let transition = &state.active_sequence().unwrap().video_transitions[0];
    let keys = transition.properties.property("gain").unwrap().channel(0).unwrap().keyframes();
    let last = keys.last().unwrap();
    assert_eq!(
        last.time,
        destination.checked_add(TimelineTime::new(4, 7).unwrap()).unwrap()
    );
    assert!(
        last.time > transition.sequence_range.end().unwrap(),
        "render span does not constrain Sequence author keys"
    );
    assert_eq!(
        state
            .selected_animation_keyframes_for_owner(crate::app::AnimationOwner::VideoTransition(id))
            .len(),
        2
    );
    let unchanged = state.active_sequence().unwrap().clone();
    let generation = state.project_author_generation();
    let history = state.authoring_history().unwrap().diagnostics();
    assert!(!state.product_action_availability().allows(&clip_action(
        CurveClipboardOperation::Copy { keyframe_ids: vec![original[0].id] }
    )));
    assert!(state
        .dispatch_action(
            clip_action(CurveClipboardOperation::Cut { keyframe_ids: vec![original[0].id] })
                .into_external_action()
        )
        .is_err());
    assert_eq!(state.active_sequence().unwrap(), &unchanged);
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
}

#[test]
fn transition_inspector_projects_sequence_time_and_original_property_identity() {
    let mut state = author();
    let original = model(&state);
    assert!(original.selected_clip.is_none());
    assert!(original.effects.is_empty() && original.clip_properties.is_empty());
    assert!(original.layer.is_none());
    let transition = original.video_transition.unwrap();
    assert_eq!(transition.properties.len(), 2);
    let gain = transition.properties.iter().find(|property| property.path == "gain").unwrap();
    seek(&mut state, seconds(1));
    key(&mut state, gain.address.clone());
    set(&mut state, gain.address.clone(), PropertyValue::Double(2.0));
    // Deliberately outside the Transition range. UI and render use the same
    // Sequence clock, without a Clip clock or Transition-range clamp.
    seek(&mut state, seconds(4));
    set(&mut state, gain.address.clone(), PropertyValue::Double(8.0));
    seek(&mut state, seconds(2));
    let actual = model(&state);
    assert!(actual.is_editable && actual.empty_message.is_none());
    let actual = actual.video_transition.unwrap();
    let property = actual
        .properties
        .iter()
        .find(|property| property.address == gain.address)
        .unwrap();
    assert_eq!(property.schema, gain.schema);
    assert_eq!(property.value, PropertyValue::Double(4.0));
    assert!(actual.current_keys.is_empty());
    let chart = &property.numeric_curve.as_ref().expect("real Sequence curve projection").curve;
    assert_eq!(chart.property, gain.address);
    assert!(
        chart.time_bounds.is_none(),
        "the visible chart is not an author time constraint"
    );
    assert!(chart.visible_range.start <= seconds(1));
    assert!(chart.visible_range.end().unwrap() >= seconds(4));
    assert_eq!(chart.author_time, seconds(2));
    assert_eq!(
        chart.keys.iter().filter(|key| key.keyframe_id.is_some()).count(),
        2
    );
}

#[test]
fn transition_inspector_key_and_reset_widgets_route_original_owner_and_history() {
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    let mut state = author();
    let snapshot = model(&state);
    let transition = snapshot.video_transition.as_ref().unwrap();
    let gain = transition.properties.iter().find(|property| property.path == "gain").unwrap();
    let address = gain.address.clone();
    let mut panel = inspector_panel(
        &snapshot,
        &Localizer::new(AppUiLocale::EnUs).expect("English locale"),
    );
    let actions = activate(
        &mut panel,
        &Localizer::new(AppUiLocale::EnUs).unwrap().text("inspector-keyframe-animated"),
    );
    assert_eq!(actions.len(), 1);
    let Some(ProductAction::VideoTransition(VideoTransitionProductAction::ToggleCurrentKey(
        payload,
    ))) = ProductAction::decode_external(&actions[0]).unwrap()
    else {
        panic!("Transition key action");
    };
    assert_eq!(payload.transition_id, transition.transition_id);
    assert_eq!(payload.parameter, address);
    state.dispatch_action(actions[0].clone()).unwrap();
    set(&mut state, address.clone(), PropertyValue::Double(3.5));
    let changed = state.active_sequence().unwrap().clone();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    let snapshot = model(&state);
    let mut panel = inspector_panel(
        &snapshot,
        &Localizer::new(AppUiLocale::EnUs).expect("English locale"),
    );
    assert!(button(
        &panel,
        &Localizer::new(AppUiLocale::EnUs).unwrap().text("inspector-keyframe-current")
    )
    .is_some());
    let actions = activate(
        &mut panel,
        &Localizer::new(AppUiLocale::EnUs)
            .expect("English locale")
            .text("parameter-reset-to-default"),
    );
    assert_eq!(actions.len(), 1);
    state.dispatch_action(actions[0].clone()).unwrap();
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history + 1
    );
    let reset = model(&state).video_transition.unwrap();
    assert_eq!(
        reset
            .properties
            .iter()
            .find(|property| property.address == address)
            .unwrap()
            .value,
        gain.schema.default_value
    );
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&changed));
    assert!(state.redo_timeline().unwrap());
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    let snapshot = model(&state);
    assert!(!snapshot.is_editable);
    let mut panel = inspector_panel(
        &snapshot,
        &Localizer::new(AppUiLocale::EnUs).expect("English locale"),
    );
    assert!(
        activate(
            &mut panel,
            &Localizer::new(AppUiLocale::EnUs).unwrap().text("inspector-keyframe-animated")
        )
        .is_empty(),
        "locked Track retains visible disabled controls"
    );
}

#[test]
fn transition_resource_widget_and_draft_retain_real_owner_and_stale_guards() {
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    let mut state = author();
    let snapshot = model(&state);
    let transition = snapshot.video_transition.as_ref().unwrap();
    let property = transition
        .properties
        .iter()
        .find(|property| property.path == "resource")
        .unwrap();
    let target = InspectorPropertyTarget::VideoTransition {
        transition_id: transition.transition_id,
        parameter: property.address.clone(),
    };
    let localizer = Localizer::new(AppUiLocale::EnUs).expect("English locale");
    let mut widget =
        inspector_property_value_widget(&localizer, property, true, Some(target.clone()));
    let actions = activate(widget.as_mut(), &localizer.text("resource-unbound"));
    assert_eq!(actions.len(), 1);
    let mondrian_editor_state::Action::Custom { payload, .. } = &actions[0] else {
        panic!("shell action");
    };
    let ResourceEditorAction::Open { target: actual } =
        serde_json::from_value(payload.clone()).unwrap()
    else {
        panic!("open resource");
    };
    assert_eq!(actual, target);
    let draft = ResourceDraft::new(
        target.clone(),
        ParameterResourceReference::Unbound,
        property.schema.clone(),
        state.authoring_session_id(),
        state.active_sequence_id(),
        state.current_project_path().map(std::path::Path::to_path_buf),
    );
    assert!(draft.matches_state(&state) && draft.matches_model(&snapshot));
    let action = draft
        .author_action(ParameterResourceReference::Uri { uri: "urn:mondrian:resource".into() })
        .unwrap();
    let Some(ProductAction::VideoTransition(VideoTransitionProductAction::SetParameterValue(
        payload,
    ))) = ProductAction::decode_external(&action).unwrap()
    else {
        panic!("Transition resource write");
    };
    assert_eq!(payload.transition_id, transition.transition_id);
    assert!(
        matches!(payload.write, ParameterValueWrite::Value { parameter, .. } if parameter == property.address)
    );
    state.dispatch_action(action).unwrap();
    assert!(
        !draft.matches_state(&state) && !draft.matches_model(&model(&state)),
        "original binding guard"
    );
    assert!(state.undo_timeline().unwrap());
    assert!(draft.matches_state(&state));
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    assert!(!draft.matches_state(&state));
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = false;
    let left = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    state.select_clip_by_id(left).unwrap();
    assert!(
        !draft.matches_state(&state) && !draft.matches_model(&model(&state)),
        "selection lease"
    );
    state.select_video_transition_by_id(transition.transition_id).unwrap();
    assert!(draft.matches_state(&state));
    let mut reopened = AppState::default();
    reopened.test_set_sequence(state.active_sequence().cloned());
    reopened.select_video_transition_by_id(transition.transition_id).unwrap();
    assert!(
        !draft.matches_state(&reopened),
        "same IDs cannot transfer the authoring session lease"
    );
}

#[test]
fn transition_inspector_numeric_drag_uses_one_original_parameter_gesture() {
    use crate::app::parameter_gesture::{ParameterGestureAction, ParameterGestureEdit};
    use mondrian_ui_core::types::{MouseButton, Point};
    let _theme = crate::app_ui::test_utils::theme_test_guard();
    let mut state = author();
    let before = state.active_sequence().unwrap().clone();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    let snapshot = model(&state);
    let transition = snapshot.video_transition.as_ref().unwrap();
    let property = transition.properties.iter().find(|property| property.path == "gain").unwrap();
    let mut widget = inspector_property_value_widget(
        &Localizer::new(AppUiLocale::EnUs).expect("English locale"),
        property,
        true,
        Some(InspectorPropertyTarget::VideoTransition {
            transition_id: transition.transition_id,
            parameter: property.address.clone(),
        }),
    );
    widget.layout(Rect::new(0.0, 0.0, 220.0, 28.0));
    let actions = RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut router = EventRouter::new(widget.id());
    let mut tree = WidgetTreeView::new(widget.as_mut());
    for event in [
        UiEvent::MouseDown {
            position: Point::new(80.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(500.0, 12.0),
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(500.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(event, &mut tree, &dispatch);
    }
    assert!(actions.borrow().iter().any(|action| matches!(ParameterGestureAction::decode(action).unwrap(),
        Some(ParameterGestureAction::Update { edit: ParameterGestureEdit::VideoTransition(ref payload), .. })
            if payload.transition_id == transition.transition_id)));
    for action in actions.into_inner() {
        state.dispatch_action(action).unwrap();
    }
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history + 1
    );
    let after = state.active_sequence().unwrap().clone();
    let projected = model(&state).video_transition.unwrap();
    assert_eq!(
        projected
            .properties
            .iter()
            .find(|p| p.address == property.address)
            .unwrap()
            .value,
        PropertyValue::Double(property.hard_max.unwrap())
    );
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
    assert!(state.redo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&after));
}

#[test]
fn transition_captions_share_registry_metadata_and_localized_builtin_names() {
    use crate::app::product_action::VideoTransitionCreateCrossDissolvePayload;
    let (key, name) = definition();
    let external = VideoTransitionType::External { definition_id: key };
    let missing_id = format!(
        "test.missing.transition.{}",
        mondrian_core::VideoTransitionId::new()
    );
    let missing = VideoTransitionType::External { definition_id: missing_id.clone() };
    let (mut state, ids) = fixture();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateCrossDissolve(
                VideoTransitionCreateCrossDissolvePayload {
                    left_clip_id: ids[0],
                    right_clip_id: ids[1],
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn, AppUiLocale::Pseudo] {
        let localizer = Localizer::new(locale).unwrap();
        let label = display_name(&VideoTransitionType::CrossDissolve, Some(&localizer));
        assert_eq!(label, localizer.text("video-transition-cross-dissolve"));
        assert_ne!(label, VideoTransitionType::CrossDissolve.definition_id());
        let projected = InspectorPanelModel::from_app_state(&state, &localizer);
        assert_eq!(projected.video_transition.unwrap().label, label);
        assert_eq!(display_name(&external, Some(&localizer)), name);
        assert_eq!(
            display_name(&missing, Some(&localizer)),
            missing_id,
            "missing definition identity is retained for plugin recovery"
        );
    }
    assert_eq!(
        display_name(&VideoTransitionType::CrossDissolve, None),
        "Cross Dissolve"
    );
}
