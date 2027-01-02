use super::*;

fn numeric_key_points(
    model: &InspectorCurveModel,
    source: &mondrian_core::automation::AnimatedProperty,
) -> Vec<(KeyframeId, CurvePoint)> {
    let Ok(end) = model.visible_range.end() else {
        return Vec::new();
    };
    source
        .channel(model.channel_index)
        .into_iter()
        .flat_map(|channel| channel.keyframes())
        .filter(|key| key.time >= model.visible_range.start && key.time <= end)
        .filter_map(|key| {
            Some((
                key.id,
                crate::app_ui::curve_tangents::project_key(
                    key.time,
                    key.value.projection(),
                    model.visible_range,
                )?,
            ))
        })
        .collect()
}

fn focused_curve_clipboard_action(
    owner: impl Into<crate::app::AnimationOwner>,
    parameter: &AnimationParameterAddress,
    channel_index: Option<usize>,
    command: mondrian_ui_widgets::CurveClipboardCommand,
    ids: &[KeyframeId],
) -> Action {
    use crate::app::product_action::{
        ClipCurveClipboardPayload, ClipProductAction, CurveClipboardOperation,
    };
    let operation = match command {
        mondrian_ui_widgets::CurveClipboardCommand::Copy => {
            CurveClipboardOperation::Copy { keyframe_ids: ids.to_vec() }
        }
        mondrian_ui_widgets::CurveClipboardCommand::Cut => {
            CurveClipboardOperation::Cut { keyframe_ids: ids.to_vec() }
        }
        mondrian_ui_widgets::CurveClipboardCommand::Paste => CurveClipboardOperation::Paste {},
    };
    match owner.into() {
        crate::app::AnimationOwner::Clip(clip_id) => ProductAction::Clip(
            ClipProductAction::CurveClipboard(Box::new(ClipCurveClipboardPayload {
                clip_id,
                parameter: parameter.clone(),
                channel_index,
                operation,
            })),
        ),
        crate::app::AnimationOwner::VideoTransition(transition_id) => {
            ProductAction::VideoTransition(
                crate::app::product_action::VideoTransitionProductAction::CurveClipboard(Box::new(
                    crate::app::product_action::VideoTransitionCurveClipboardPayload {
                        transition_id,
                        parameter: parameter.clone(),
                        operation,
                    },
                )),
            )
        }
    }
    .into_external_action()
}

pub(super) fn numeric_curve_editor(
    localizer: &Localizer,
    target: Option<ParameterCurveGestureTarget>,
    model: InspectorCurveModel,
    can_edit: bool,
    allowed_interpolations: Option<Vec<ParameterInterpolation>>,
    on_edit: impl Fn(&InspectorCurveModel, CurveEdit) -> Option<Action> + 'static,
    on_interpolation: impl Fn(&InspectorCurveModel, &[KeyframeId], InterpolationType) -> Option<Action>
        + 'static,
) -> CurveEditor {
    let tangents = numeric_tangents(&model, &model.curve_source);
    let points = model.keys.iter().map(|key| key.point).collect();
    let point_policies = model
        .keys
        .iter()
        .map(|key| {
            if key.keyframe_id.is_some() {
                CurvePointPolicy::editable()
            } else {
                CurvePointPolicy::anchor()
            }
        })
        .collect();
    let on_interpolation = std::rc::Rc::new(
        move |model: &InspectorCurveModel, ids: &[KeyframeId], interpolation| {
            if !can_edit {
                return None;
            }
            let edit = ClipCurveEditPayload::SetInterpolations {
                keyframe_ids: ids.to_vec(),
                interpolation,
            };
            let candidate = crate::app::preview_numeric_curve_edit(
                &model.curve_source,
                model.time_bounds,
                model.channel_index,
                &edit,
            )
            .ok()?;
            if candidate == *model.curve_source {
                return None;
            }
            on_interpolation(model, ids, interpolation)
        },
    );
    let interpolation_choices = [
        InterpolationType::Hold,
        InterpolationType::Linear,
        InterpolationType::Bezier,
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
        InterpolationType::EaseIn,
        InterpolationType::EaseOut,
    ]
    .into_iter()
    .filter(|mode| {
        let family = match mode {
            InterpolationType::Hold => ParameterInterpolation::Hold,
            InterpolationType::Linear => ParameterInterpolation::Linear,
            _ => ParameterInterpolation::Bezier,
        };
        allowed_interpolations.as_ref().is_none_or(|allowed| allowed.contains(&family))
    })
    .map(|mode| {
        let id = keyframe_interpolation_message_id(mode);
        (mode, localizer.text(id), id)
    })
    .collect::<Vec<_>>();
    let clipboard_target = target.as_ref().and_then(|target| match target {
        ParameterCurveGestureTarget::Clip { clip_id, parameter, channel_index } => Some((
            crate::app::AnimationOwner::Clip(*clip_id),
            parameter.clone(),
            Some(*channel_index),
        )),
        ParameterCurveGestureTarget::Effect { clip_id, parameter, .. } => Some((
            crate::app::AnimationOwner::Clip(*clip_id),
            parameter.clone(),
            None,
        )),
        ParameterCurveGestureTarget::VideoTransition { transition_id, parameter } => Some((
            crate::app::AnimationOwner::VideoTransition(*transition_id),
            parameter.clone(),
            None,
        )),
        ParameterCurveGestureTarget::Audio { .. } => None,
    });
    let menu_clipboard_target = clipboard_target.clone();
    let cut_label = localizer.text("command-edit-cut");
    let copy_label = localizer.text("command-edit-copy");
    let paste_label = localizer.text("command-edit-paste");
    let menu_model = model.clone();
    let display_points = model.display_points.clone();
    let preview_model = model.clone();
    let mut preview_source = preview_model.curve_source.clone();
    let mut preview_origin = None;
    let pending_action = std::rc::Rc::new(std::cell::RefCell::new(None));
    let preview_action = pending_action.clone();
    let ids = model.keys.iter().map(|key| key.keyframe_id).collect();
    let mut editor = CurveEditor::with_author_points(points, model.value_axis)
        .with_time_axis(model.visible_range)
        .with_frame_time_step(model.frame_time_step)
        .with_keyboard_help(
            localizer.text("curve-editor-name"),
            localizer.text(if can_edit {
                "curve-editor-clipboard-keyboard-help"
            } else if clipboard_target.is_some() {
                "curve-editor-read-only-clipboard-keyboard-help"
            } else {
                "curve-editor-read-only-keyboard-help"
            }),
        )
        .with_view_key(target.as_ref().and_then(|target| serde_json::to_string(target).ok()))
        .with_keyframe_ids(ids)
        .with_selection_projection(model.selected_keyframe_ids.iter().copied())
        .with_selection_deletion()
        .with_selection_time_movement()
        .with_selection_value_movement()
        .with_tangents(tangents)
        .with_preview_projection(move |event| match event {
            CurveGestureEvent::Begin(_) => {
                preview_origin = Some(preview_source.clone());
                None
            }
            CurveGestureEvent::Edit { edit, .. } => {
                let mut candidate_source = preview_source.clone();
                if matches!(
                    edit,
                    CurveEdit::Move { .. }
                        | CurveEdit::Insert { .. }
                        | CurveEdit::Handle { .. }
                        | CurveEdit::TransformMany { .. }
                ) && let Some(origin) = &preview_origin
                {
                    candidate_source = origin.clone();
                }
                *preview_action.borrow_mut() = None;
                let mut live_model = preview_model.clone();
                live_model.curve_source = candidate_source.clone();
                let action = on_edit(&live_model, edit.clone())?;
                let display_points =
                    preview_numeric_curve_points(&live_model, &mut candidate_source, edit)?;
                if candidate_source == preview_source {
                    return None;
                }
                preview_source = candidate_source;
                *preview_action.borrow_mut() = Some(action);
                Some(CurvePreview {
                    virtual_boundaries: crate::app_ui::curve_tangents::virtual_boundary_points(
                        preview_source
                            .channel(preview_model.channel_index)?
                            .keyframes()
                            .iter()
                            .map(|key| key.time),
                        preview_model.visible_range,
                        &display_points,
                    )?,
                    key_points: numeric_key_points(&preview_model, &preview_source),
                    display_points,
                    tangents: numeric_tangents(&preview_model, &preview_source),
                })
            }
            CurveGestureEvent::Cancel(_) => {
                if let Some(origin) = preview_origin.take() {
                    preview_source = origin;
                }
                None
            }
            CurveGestureEvent::Finish(_) => {
                preview_origin = None;
                None
            }
        })
        .with_point_policies(point_policies)
        .with_display_points(display_points)
        .with_selection_context_menu(move |ids| {
            let mut items: Vec<_> = interpolation_choices
                .iter()
                .map(|(mode, label, message)| {
                    let checked = !ids.is_empty()
                        && ids.iter().all(|id| {
                            menu_model
                                .keys
                                .iter()
                                .find(|key| key.keyframe_id == Some(*id))
                                .is_some_and(|key| key.interpolation == Some(*mode))
                        });
                    MenuItem::new(label.clone(), on_interpolation(&menu_model, ids, *mode))
                        .with_message_id(*message)
                        .checked(checked)
                })
                .collect();
            if let Some((owner, parameter, channel_index)) = &menu_clipboard_target {
                use mondrian_ui_widgets::CurveClipboardCommand;
                items.push(MenuItem::separator());
                items.push(
                    MenuItem::new(
                        cut_label.clone(),
                        (can_edit && !ids.is_empty()).then(|| {
                            focused_curve_clipboard_action(
                                *owner,
                                parameter,
                                *channel_index,
                                CurveClipboardCommand::Cut,
                                ids,
                            )
                        }),
                    )
                    .with_message_id("command-edit-cut"),
                );
                items.push(
                    MenuItem::new(
                        copy_label.clone(),
                        (!ids.is_empty()).then(|| {
                            focused_curve_clipboard_action(
                                *owner,
                                parameter,
                                *channel_index,
                                CurveClipboardCommand::Copy,
                                ids,
                            )
                        }),
                    )
                    .with_message_id("command-edit-copy"),
                );
                items.push(
                    MenuItem::new(
                        paste_label.clone(),
                        can_edit.then(|| {
                            focused_curve_clipboard_action(
                                *owner,
                                parameter,
                                *channel_index,
                                CurveClipboardCommand::Paste,
                                ids,
                            )
                        }),
                    )
                    .with_message_id("command-edit-paste"),
                );
            }
            items
        })
        .editable(can_edit);
    if let Some((owner, parameter, channel_index)) = clipboard_target {
        editor = editor.on_clipboard(move |command, ids| {
            if !can_edit && command != mondrian_ui_widgets::CurveClipboardCommand::Copy {
                return None;
            }
            Some(focused_curve_clipboard_action(
                owner,
                &parameter,
                channel_index,
                command,
                ids,
            ))
        });
    }
    editor.on_gesture(move |event| match event {
        CurveGestureEvent::Begin(gesture_id) => target
            .clone()
            .map(|target| ParameterGestureAction::BeginCurve { gesture_id, target }.action()),
        CurveGestureEvent::Edit { gesture_id, .. } => {
            let action = pending_action.borrow_mut().take()?;
            if let Some(gesture_id) = gesture_id {
                ParameterGestureEdit::from_action(&action)
                    .map(|edit| ParameterGestureAction::Update { gesture_id, edit }.action())
            } else {
                Some(action)
            }
        }
        CurveGestureEvent::Finish(gesture_id) => {
            Some(ParameterGestureAction::Finish { gesture_id }.action())
        }
        CurveGestureEvent::Cancel(gesture_id) => {
            Some(ParameterGestureAction::Cancel { gesture_id }.action())
        }
    })
}

/// Derive graph samples through the same canonical preparation as the author action.
pub(in crate::app_ui::panels) fn preview_numeric_curve_points(
    model: &InspectorCurveModel,
    source: &mut std::sync::Arc<mondrian_core::automation::AnimatedProperty>,
    edit: CurveEdit,
) -> Option<Vec<CurvePoint>> {
    let edit = numeric_curve_edit_payload(model, edit)?;
    let property = crate::app::preview_numeric_curve_edit(
        source,
        model.time_bounds,
        model.channel_index,
        &edit,
    )
    .ok()?;
    let display = (0..=128)
        .map(|index| {
            let time = model
                .visible_range
                .start
                .checked_add(
                    model
                        .visible_range
                        .duration
                        .checked_scale(TimeScale::new(index, 128).ok()?)
                        .ok()?,
                )
                .ok()?;
            let value = curve_channel_value(&property, model.channel_index, time)?;
            Some(CurvePoint { x: index as f32 / 128.0, y: value })
        })
        .collect::<Option<Vec<_>>>()?;
    *source = std::sync::Arc::new(property);
    Some(display)
}

pub(super) fn numeric_curve_edit_payload(
    model: &InspectorCurveModel,
    edit: CurveEdit,
) -> Option<ClipCurveEditPayload> {
    let edit = match edit {
        CurveEdit::TransformMany { keyframe_ids, time_delta, value_delta } => {
            ClipCurveEditPayload::TransformMany { keyframe_ids, time_delta, value_delta, steps: 1 }
        }
        CurveEdit::NudgeValue { keyframe_id, delta, steps } => {
            let key = model
                .curve_source
                .channel(model.channel_index)?
                .keyframes()
                .iter()
                .find(|key| key.id == keyframe_id)?;
            let contract = model.curve_source.numeric_curve_contract(model.channel_index)?;
            let scalar = match key.value {
                AnimationChannelValue::Integer(value) => PropertyValue::Int(value),
                AnimationChannelValue::Number(value) => PropertyValue::Double(value),
                AnimationChannelValue::Choice(_)
                | AnimationChannelValue::Bytes(_)
                | AnimationChannelValue::MaskCorrespondencePoints(_)
                | AnimationChannelValue::ParametricCurves(_) => return None,
            };
            let value = match contract.offset_scalar(scalar, delta, steps)? {
                PropertyValue::Int(value) => AnimationChannelValue::Integer(value),
                PropertyValue::Double(value) => AnimationChannelValue::Number(value),
                _ => return None,
            };
            ClipCurveEditPayload::Move { keyframe_id, time: None, value: Some(value) }
        }
        CurveEdit::NudgeValueMany { keyframe_ids, delta, steps } => {
            ClipCurveEditPayload::OffsetValuesMany { keyframe_ids, delta, steps }
        }
        CurveEdit::NudgeTimeMany { keyframe_ids, delta } => {
            ClipCurveEditPayload::ShiftMany { keyframe_ids, delta }
        }
        CurveEdit::NudgeTime { keyframe_id, side, delta } => {
            if let Some(side) = side {
                let control = model
                    .curve_source
                    .channel_keyframe_controls(model.channel_index)
                    .find(|control| control.keyframe_id == keyframe_id && control.side == side)?;
                ClipCurveEditPayload::EditHandle {
                    keyframe_id,
                    side,
                    edit: crate::app_ui::curve_tangents::nudge_handle_time(control, delta)?,
                }
            } else {
                let channel = model.curve_source.channel(model.channel_index)?;
                let key = channel.keyframes().iter().find(|key| key.id == keyframe_id)?;
                let time = crate::app_ui::curve_tangents::nudge_key_time(
                    key.time,
                    delta,
                    model.visible_range,
                    channel.keyframes().iter().map(|key| key.time),
                )?;
                ClipCurveEditPayload::Move { keyframe_id, time: Some(time), value: None }
            }
        }
        CurveEdit::Handle { keyframe_id: id, side, point } => {
            let key = model
                .curve_source
                .channel(model.channel_index)?
                .keyframes()
                .iter()
                .find(|key| key.id == id)?;
            let handle =
                model.curve_source.channel_keyframe_handle(model.channel_index, id, side)?;
            let tangent = numeric_tangents(model, &model.curve_source)
                .into_iter()
                .find(|tangent| tangent.keyframe_id == id && tangent.side == side)?;
            let edit = crate::app_ui::curve_tangents::lower(
                tangent,
                point,
                (key.time, key.value.projection()),
                handle,
                model.visible_range,
            )?;
            ClipCurveEditPayload::EditHandle { keyframe_id: id, side, edit }
        }
        CurveEdit::Insert { keyframe_id, point, .. } => ClipCurveEditPayload::Upsert {
            keyframe_id: Some(keyframe_id),
            point: inspector_curve_point_payload(model, point)?,
        },
        CurveEdit::Move { target, point } => {
            let (identity, reference) = match target {
                CurvePointTarget::Keyframe(id) => {
                    let key = model
                        .curve_source
                        .channel(model.channel_index)?
                        .keyframes()
                        .iter()
                        .find(|key| key.id == id)?;
                    let reference = crate::app_ui::curve_tangents::project_key(
                        key.time,
                        key.value.projection(),
                        model.visible_range,
                    )?;
                    (Some(id), reference)
                }
                CurvePointTarget::VirtualBoundary(boundary) => {
                    let (x, time) = match boundary {
                        mondrian_ui_widgets::CurveBoundary::Start => {
                            (0.0, model.visible_range.start)
                        }
                        mondrian_ui_widgets::CurveBoundary::End => {
                            (1.0, model.visible_range.end().ok()?)
                        }
                    };
                    (
                        None,
                        CurvePoint {
                            x,
                            y: curve_channel_value(&model.curve_source, model.channel_index, time)?,
                        },
                    )
                }
                CurvePointTarget::Snapshot(_) => return None,
            };
            if let Some(keyframe_id) = identity {
                let key = model
                    .curve_source
                    .channel(model.channel_index)?
                    .keyframes()
                    .iter()
                    .find(|key| key.id == keyframe_id)?;
                let time = if point.x == reference.x {
                    key.time
                } else {
                    crate::app::numeric_curve_author_time(model.visible_range, f64::from(point.x))
                        .ok()?
                };
                let value = if point.y == reference.y {
                    key.value.clone()
                } else {
                    crate::app::numeric_curve_author_value(&model.curve_source, point.y).ok()?
                };
                ClipCurveEditPayload::Move { keyframe_id, time: Some(time), value: Some(value) }
            } else {
                ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: inspector_curve_point_payload(model, point)?,
                }
            }
        }
        CurveEdit::DeleteMany { keyframe_ids } => {
            ClipCurveEditPayload::RemoveMany { keyframe_ids, retain_time: model.author_time }
        }
        CurveEdit::Delete { target } => {
            let CurvePointTarget::Keyframe(keyframe_id) = target else {
                return None;
            };
            ClipCurveEditPayload::Remove { keyframe_id }
        }
    };
    Some(edit)
}

pub(in crate::app_ui::panels) fn inspector_curve_edit_action(
    selection: Option<SelectedClipRef>,
    model: &InspectorCurveModel,
    edit: CurveEdit,
) -> Option<Action> {
    let selection = selection?;
    Some(clip_edit_numeric_curve_action(
        ClipEditNumericCurvePayload {
            channel_index: model.channel_index,
            clip_id: selection.clip_id,
            parameter: model.property.clone(),
            edit: numeric_curve_edit_payload(model, edit)?,
        },
    ))
}

/// Lower a projected Effect curve interaction to its canonical author action.
pub(in crate::app_ui::panels) fn effect_curve_edit_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    model: &InspectorCurveModel,
    edit: CurveEdit,
) -> Option<Action> {
    let selection = selection?;
    Some(visual_effect_edit_numeric_curve_action(
        VisualEffectEditNumericCurvePayload {
            clip_id: selection.clip_id,
            effect_id,
            parameter: model.property.clone(),
            edit: numeric_curve_edit_payload(model, edit)?,
        },
    ))
}

pub(in crate::app_ui::panels) fn inspector_curve_point_payload(
    model: &InspectorCurveModel,
    point: CurvePoint,
) -> Option<ClipCurveAuthorPoint> {
    Some(ClipCurveAuthorPoint {
        time: crate::app::numeric_curve_author_time(model.visible_range, f64::from(point.x))
            .ok()?,
        value: crate::app::numeric_curve_author_value(&model.curve_source, point.y).ok()?,
    })
}
