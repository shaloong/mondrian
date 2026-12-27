use super::*;

pub(in crate::app_ui::panels) fn audio_scope_occurrence_control(
    selector: &crate::app_ui::audio_processor_rack::AudioScopeOccurrenceSelectorModel,
) -> Dropdown {
    let items = selector
        .options
        .iter()
        .map(|option| {
            MenuItem::new(
                option.label.clone(),
                crate::app::product_action::ProductAction::Audio(
                    crate::app::product_action::AudioProductAction::SelectScopeOccurrence(
                        option.intent,
                    ),
                )
                .into_external_action(),
            )
        })
        .collect();
    Dropdown::new(selector.selected_label.clone(), items).with_max_visible_items(8)
}

#[derive(serde::Serialize)]
enum AudioRackControlSubject<'a> {
    Rack,
    Parameter(&'a mondrian_core::automation::ParameterSchema),
    InputBus(&'a str),
    Route(mondrian_core::AudioRouteId),
}

fn audio_rack_control_inspection_key(
    rack: &AudioProcessorRackModel,
    processor: Option<&crate::app_ui::audio_processor_rack::AudioProcessorInstanceModel>,
    role: &str,
    subject: AudioRackControlSubject<'_>,
) -> Option<String> {
    serde_json::to_string(&(
        "audio-rack-control",
        rack.address,
        rack.input_inspection_target,
        processor.map(|processor| (processor.processor_id, &processor.definition)),
        role,
        subject,
    ))
    .ok()
}

fn assign_numeric_control_inspection_key(widget: &mut dyn Widget, key: Option<String>) {
    if let Some(node) = widget.accessibility() {
        match node.role {
            mondrian_ui_core::AccessibilityRole::Slider => {
                widget.set_control_inspection_key(key);
                return;
            }
            mondrian_ui_core::AccessibilityRole::TextInput => {
                widget.set_control_inspection_key(key.map(|key| format!("{key}:numeric-entry")));
                return;
            }
            _ => {}
        }
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child_mut(index) {
            assign_numeric_control_inspection_key(child, key.clone());
        }
    }
}

pub(in crate::app_ui::panels) fn with_audio_processor_rack_sections(
    mut panel: PropertyPanel,
    racks: &[AudioProcessorRackModel],
    surface_editable: bool,
    localizer: &Localizer,
) -> PropertyPanel {
    for (rack_index, rack) in racks.iter().enumerate() {
        let rack_can_edit = surface_editable && rack.is_editable;
        let duplicate_title_count =
            racks.iter().filter(|candidate| candidate.title == rack.title).count();
        let title = if duplicate_title_count == 1 {
            rack.title.clone()
        } else {
            format!("{} {}", rack.title, rack_index + 1)
        };
        let mut insert_items: Vec<MenuItem> = rack
            .insert_options
            .iter()
            .map(|option| {
                let default_action = audio_processor_insert_option_action(rack, &option.choice);
                if let crate::app_ui::audio_processor_rack::AudioProcessorInsertChoice::Clap(
                    plugin_id,
                ) = &option.choice
                {
                    MenuItem::submenu(
                        option.label.clone(),
                        vec![
                            MenuItem::new(
                                localizer.text("clap-port-preset-default"),
                                default_action,
                            ),
                            MenuItem::new(
                                localizer.text("clap-port-preset-open"),
                                crate::app_ui::clap_port_preset_dialog::open_action(
                                    rack.address,
                                    plugin_id,
                                    &option.label,
                                ),
                            ),
                        ],
                    )
                } else {
                    MenuItem::new(option.label.clone(), default_action)
                }
            })
            .collect();
        insert_items.push(MenuItem::separator());
        insert_items.push(MenuItem::new(
            localizer.text("audio-rack-install-clap"),
            app_shell_install_clap_library_dialog_action(),
        ));
        insert_items.push(MenuItem::new(
            localizer.text("audio-rack-install-vst3-bundle"),
            app_shell_install_vst3_bundle_dialog_action(),
        ));
        insert_items.push(MenuItem::new(
            localizer.text("audio-rack-install-vst3-file"),
            app_shell_install_vst3_binary_dialog_action(),
        ));
        let mut rack_section = PropertySection::new(title)
            .with_row(PropertyRow::new(
                localizer.text("audio-rack-scope-row"),
                Box::new(Label::new(rack.ownership_label.clone()).muted()),
            ))
            .with_row(PropertyRow::new(
                localizer.text("audio-rack-add-row"),
                Box::new(
                    Dropdown::new(localizer.text("audio-rack-add-processor"), insert_items)
                        .with_control_inspection_key(audio_rack_control_inspection_key(
                            rack,
                            None,
                            "add-processor",
                            AudioRackControlSubject::Rack,
                        ))
                        .with_max_visible_items(8)
                        .enabled(rack_can_edit),
                ),
            ));
        if let Some(selector) = &rack.scope_occurrence_selector {
            rack_section = rack_section.with_row(PropertyRow::new(
                localizer.text("audio-rack-occurrence-row"),
                Box::new({
                    let mut control = audio_scope_occurrence_control(selector);
                    control.set_control_inspection_key(
                        serde_json::to_string(&(
                            "audio-scope-occurrence-navigation",
                            rack.address,
                            selector.clip_id,
                        ))
                        .ok(),
                    );
                    control
                }),
            ));
        }
        if let Some(reason) = &rack.edit_disabled_reason {
            rack_section = rack_section.with_row(PropertyRow::new(
                localizer.text("mixer-read-only"),
                Box::new(Label::new(reason.clone()).muted()),
            ));
        }
        if let Some(automation) = &rack.scope_input_gain_automation {
            rack_section = rack_section.with_row(
                PropertyRow::new(
                    localizer.text("audio-rack-scope-input-curve"),
                    audio_automation_curve_control(automation, localizer),
                )
                .with_height(118.0),
            );
        }
        panel = panel.with_section(rack_section);

        for (processor_index, processor) in rack.processors.iter().enumerate() {
            let rack_for_bypass = rack.clone();
            let processor_for_bypass = processor.clone();
            let can_move_up = rack_can_edit && processor_index > 0;
            let can_move_down = rack_can_edit && processor_index + 1 < rack.processors.len();
            let move_up = if processor_index > 0 {
                audio_processor_move_before_action(
                    rack,
                    processor,
                    rack.processors[processor_index - 1].processor_id,
                )
            } else {
                audio_processor_move_before_action(rack, processor, processor.processor_id)
            };
            let move_down = if processor_index + 2 < rack.processors.len() {
                audio_processor_move_before_action(
                    rack,
                    processor,
                    rack.processors[processor_index + 2].processor_id,
                )
            } else {
                audio_processor_move_to_end_action(rack, processor)
            };
            let mut move_up_control = effect_icon_button(
                AppIcon::CaretUp,
                localizer.text("audio-rack-move-up"),
                localizer.text("audio-rack-move-up-tooltip"),
                can_move_up,
                Some(move_up),
            );
            move_up_control.set_control_inspection_key(audio_rack_control_inspection_key(
                rack,
                Some(processor),
                "move-up",
                AudioRackControlSubject::Rack,
            ));
            let mut move_down_control = effect_icon_button(
                AppIcon::CaretDown,
                localizer.text("audio-rack-move-down"),
                localizer.text("audio-rack-move-down-tooltip"),
                can_move_down,
                Some(move_down),
            );
            move_down_control.set_control_inspection_key(audio_rack_control_inspection_key(
                rack,
                Some(processor),
                "move-down",
                AudioRackControlSubject::Rack,
            ));
            let mut remove_control = effect_icon_button(
                AppIcon::Trash,
                localizer.text("audio-rack-remove"),
                localizer.text("audio-rack-remove-tooltip"),
                rack_can_edit,
                Some(audio_processor_remove_action(rack, processor)),
            );
            remove_control.set_control_inspection_key(audio_rack_control_inspection_key(
                rack,
                Some(processor),
                "remove",
                AudioRackControlSubject::Rack,
            ));
            let mut section =
                PropertySection::new(processor.label.clone()).with_row(PropertyRow::new(
                    localizer.text("mixer-controls"),
                    Box::new(
                        FlexContainer::row(vec![
                            FlexChild::flex(
                                Box::new(
                                    Checkbox::new(
                                        localizer.text("audio-rack-bypass"),
                                        processor.bypassed,
                                    )
                                    .with_control_inspection_key(audio_rack_control_inspection_key(
                                        rack,
                                        Some(processor),
                                        "bypass",
                                        AudioRackControlSubject::Rack,
                                    ))
                                    .enabled(rack_can_edit)
                                    .on_change(
                                        move |bypassed| {
                                            audio_processor_bypass_action(
                                                &rack_for_bypass,
                                                &processor_for_bypass,
                                                bypassed,
                                            )
                                        },
                                    ),
                                ),
                                1.0,
                            ),
                            FlexChild::fixed(move_up_control),
                            FlexChild::fixed(move_down_control),
                            FlexChild::fixed(remove_control),
                        ])
                        .with_gap(8.0),
                    ),
                ));
            if processor.native_format.is_some() {
                let rebind = audio_processor_rebind_native_action(rack, processor);
                section = section.with_row(PropertyRow::new(
                    localizer.text("audio-rack-plugin-binding"),
                    Box::new(
                        Button::new(localizer.text("audio-rack-rebind-installed"))
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "rebind",
                                AudioRackControlSubject::Rack,
                            ))
                            .enabled(rebind.is_some())
                            .on_click(rebind),
                    ),
                ));
            }
            if let Some(editor) = &processor.native_editor {
                section = section.with_row(PropertyRow::new(
                    localizer.text("native-editor-row"),
                    Box::new(
                        Button::new(localizer.text(editor.label_key))
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "native-editor",
                                AudioRackControlSubject::Rack,
                            ))
                            .enabled(editor.action.is_some())
                            .on_click(editor.action.clone()),
                    ),
                ));
            }
            if let Some(query) = &processor.input_query {
                let action = crate::app::product_action::ProductAction::Audio(
                    crate::app::product_action::AudioProductAction::QueryProcessorInputs(
                        query.payload,
                    ),
                )
                .into_external_action();
                section = section.with_row(PropertyRow::new(
                    localizer.text("audio-input-row"),
                    Box::new(
                        Button::new(query.button_label.clone())
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "input-query",
                                AudioRackControlSubject::Rack,
                            ))
                            .on_click(Some(action)),
                    ),
                ));
                section = section.with_row(PropertyRow::new(
                    localizer.text("audio-input-status"),
                    Box::new(Label::new(query.status_label.clone()).muted()),
                ));
                if let Some(name) = &query.main_input_name {
                    section = section.with_row(PropertyRow::new(
                        localizer.text("audio-input-main-name"),
                        Box::new(Label::new(name.clone())),
                    ));
                }
            }
            for parameter in &processor.parameters {
                let label = audio_processor_parameter_label(parameter, localizer);
                if parameter.keyframe_count > 0 {
                    section = section.with_row(PropertyRow::new(
                        label.clone(),
                        Box::new(
                            Label::new(mixer_automation_label(localizer, parameter.keyframe_count))
                                .muted(),
                        ),
                    ));
                } else if let Some(numeric) = parameter
                    .schema
                    .numeric
                    .as_ref()
                    .and_then(|contracts| contracts.first())
                    .copied()
                {
                    let can_reset = rack_can_edit
                        && parameter
                            .schema
                            .default_value
                            .to_channel_values()
                            .first()
                            .is_some_and(|value| Some(*value) != parameter.static_value);
                    let reset_action = crate::app::ui_actions::audio_processor_rack_edit_action(
                        mondrian_timeline::AudioProcessorRackEditRequest {
                            address: rack.address,
                            edit:
                                mondrian_timeline::AudioProcessorRackEdit::ResetParameterToDefault {
                                    processor_id: processor.processor_id,
                                    parameter_id: parameter.parameter_id.clone(),
                                },
                        },
                    );
                    let reset = Button::new(localizer.text("parameter-reset-to-default"))
                        .with_control_inspection_key(audio_rack_control_inspection_key(
                            rack,
                            Some(processor),
                            "parameter-reset",
                            AudioRackControlSubject::Parameter(&parameter.schema),
                        ))
                        .minimal()
                        .enabled(can_reset)
                        .on_click(Some(reset_action));
                    let mut scalar = audio_processor_static_parameter_control(
                        rack,
                        processor,
                        parameter,
                        numeric,
                        rack_can_edit,
                        localizer,
                    );
                    name_numeric_control(scalar.as_mut(), &label);
                    let value = FlexContainer::row(vec![
                        FlexChild::flex(scalar, 1.0),
                        FlexChild::fixed(Box::new(reset)),
                    ])
                    .with_gap(mondrian_ui_theme::current_theme().spacing.xs);
                    section = section.with_row(PropertyRow::new(label.clone(), Box::new(value)));
                } else {
                    section = section.with_row(PropertyRow::new(
                        label.clone(),
                        Box::new(
                            Label::new(localizer.text("audio-rack-nonnumeric-parameter")).muted(),
                        ),
                    ));
                }
                if let Some(automation) = &parameter.automation {
                    section = section.with_row(
                        PropertyRow::new(
                            localizer.format_text("audio-rack-parameter-curve", "name", &label),
                            audio_automation_curve_control(automation, localizer),
                        )
                        .with_height(118.0),
                    );
                }
            }
            for input in &processor.sidechain_inputs {
                let items = input
                    .options
                    .iter()
                    .map(|option| {
                        MenuItem::new(
                            option.label.clone(),
                            crate::app_ui::audio_sidechain::connection_action(option),
                        )
                    })
                    .collect();
                section = section.with_row(PropertyRow::new(
                    input.label.clone(),
                    Box::new(
                        Dropdown::new(localizer.text("audio-sidechain-add-source"), items)
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "sidechain-add-source",
                                AudioRackControlSubject::InputBus(&input.bus_key),
                            ))
                            .with_max_visible_items(12),
                    ),
                ));
            }
            for route in &processor.sidechain_routes {
                let mut items = vec![MenuItem::new(
                    route.source_label.clone(),
                    None::<mondrian_editor_state::Action>,
                )
                .checked(true)];
                items.extend(route.rewire_options.iter().map(|option| {
                    MenuItem::new(
                        option.label.clone(),
                        crate::app_ui::audio_sidechain::rewire_action(option),
                    )
                }));
                section = section.with_row(PropertyRow::new(
                    localizer.text("audio-sidechain-source"),
                    Box::new(
                        Dropdown::new(route.source_label.clone(), items)
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "sidechain-source",
                                AudioRackControlSubject::Route(route.route_id),
                            ))
                            .with_max_visible_items(12)
                            .enabled(route.is_editable && !route.rewire_options.is_empty()),
                    ),
                ));
                let enabled_route = route.clone();
                section = section.with_row(PropertyRow::new(
                    route.label.clone(),
                    Box::new(
                        Checkbox::new(localizer.text("mixer-pass-signal"), route.enabled)
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "sidechain-enabled",
                                AudioRackControlSubject::Route(route.route_id),
                            ))
                            .enabled(route.is_editable)
                            .on_change(move |enabled| {
                                crate::app_ui::audio_sidechain::enabled_action(
                                    &enabled_route,
                                    enabled,
                                )
                            }),
                    ),
                ));
                if let Some(value) = route.static_gain {
                    let label = format!("{} (dB)", localizer.text("audio-sidechain-level"));
                    section = section.with_row(PropertyRow::new(
                        label.clone(),
                        audio_gain_scalar_control(value, route.scalar_target.clone(), &label),
                    ));
                } else {
                    section = section.with_row(PropertyRow::new(
                        localizer.text("audio-sidechain-level"),
                        Box::new(
                            Label::new(mixer_automation_label(
                                localizer,
                                route.automation_key_count,
                            ))
                            .muted(),
                        ),
                    ));
                }
                if let Some(automation) = &route.gain_automation {
                    section = section.with_row(
                        PropertyRow::new(
                            localizer.text("audio-sidechain-level-curve"),
                            audio_automation_curve_control(automation, localizer),
                        )
                        .with_height(118.0),
                    );
                }
                if let Some(reason) = &route.disabled_reason {
                    section = section.with_row(PropertyRow::new(
                        localizer.text("audio-sidechain-status"),
                        Box::new(Label::new(reason.clone()).muted()),
                    ));
                }
                let action = crate::app_ui::audio_sidechain::remove_action(route);
                section = section.with_row(PropertyRow::new(
                    localizer.text("audio-sidechain-controls"),
                    Box::new(
                        Button::new(localizer.text("audio-sidechain-disconnect"))
                            .with_control_inspection_key(audio_rack_control_inspection_key(
                                rack,
                                Some(processor),
                                "sidechain-disconnect",
                                AudioRackControlSubject::Route(route.route_id),
                            ))
                            .enabled(action.is_some())
                            .on_click(action),
                    ),
                ));
            }
            panel = panel.with_section(section);
        }
    }
    panel
}

// This single gain adapter captures only the closed scalar owner. It does
// not retain a Channel/Rack, routes, native metadata or old callbacks.
pub(super) fn audio_gain_scalar_control(
    value_db: f64,
    target: Option<crate::app::parameter_gesture::AudioScalarGestureTarget>,
    label: &str,
) -> Box<dyn Widget> {
    audio_gain_pair(value_db, target, label, false)
}

pub(super) fn audio_gain_pair(
    value_db: f64,
    target: Option<crate::app::parameter_gesture::AudioScalarGestureTarget>,
    label: &str,
    vertical: bool,
) -> Box<dyn Widget> {
    let key = target
        .as_ref()
        .and_then(|target| serde_json::to_string(&("audio-scalar-control", target)).ok());
    let enabled = target.is_some();
    const MIN_DB: f64 = -60.0;
    const MAX_DB: f64 = 12.0;
    // NumericSliderInputControl presents its soft range as a unit interval.
    const fn position(db: f64) -> f32 {
        ((db - MIN_DB) / (MAX_DB - MIN_DB)) as f32
    }
    let mut pair = numeric_slider_pair(
        value_db,
        MIN_DB,
        MAX_DB,
        AUDIO_GAIN_DB_MIN,
        AUDIO_GAIN_DB_MAX,
        Some(0.1),
        1,
        enabled,
        move |value| target.as_ref()?.set_action(value),
    );
    if vertical {
        const MARKS: &[(f32, &str)] = &[
            (position(0.0), "0"),
            (position(-12.0), "−12"),
            (position(-24.0), "−24"),
            (position(-36.0), "−36"),
            (position(-48.0), "−48"),
        ];
        pair.slider = pair.slider.vertical().with_scale_marks(MARKS);
        pair.layout = mondrian_ui_layout::FlexLayout {
            gap: current_theme().spacing.xs,
            align_items: AlignItems::Stretch,
            ..mondrian_ui_layout::FlexLayout::column()
        };
    }
    let mut control: Box<dyn Widget> = Box::new(pair);
    assign_numeric_control_inspection_key(control.as_mut(), key);
    name_numeric_control(control.as_mut(), label);
    control
}

// Adopt the same current localized label painted by this concrete property
// row. Names are presentation metadata and never participate in owner identity.
fn name_numeric_control(widget: &mut dyn Widget, name: &str) {
    if widget.accessibility().is_some_and(|node| {
        matches!(
            node.role,
            mondrian_ui_core::AccessibilityRole::Slider
                | mondrian_ui_core::AccessibilityRole::TextInput
        )
    }) {
        widget.set_accessible_name(Some(name.to_owned()));
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child_mut(index) {
            name_numeric_control(child, name);
        }
    }
}

/// Format parameter units using localized words and standard scientific symbols.
pub(in crate::app_ui::panels) fn audio_processor_parameter_label(
    parameter: &crate::app_ui::audio_processor_rack::AudioProcessorParameterModel,
    localizer: &Localizer,
) -> String {
    parameter_label_with_unit(&parameter.label, parameter.schema.unit, localizer)
}

pub(super) fn parameter_label_with_unit(
    label: &str,
    unit: ParameterUnit,
    localizer: &Localizer,
) -> String {
    let unit: std::borrow::Cow<'_, str> = match unit {
        ParameterUnit::Decibels => "dB".into(),
        ParameterUnit::Milliseconds => "ms".into(),
        ParameterUnit::Frames => localizer.text("parameter-unit-frames").into(),
        ParameterUnit::Samples => localizer.text("parameter-unit-samples").into(),
        ParameterUnit::Percent => "%".into(),
        ParameterUnit::Degrees => "°".into(),
        ParameterUnit::Pixels => "px".into(),
        ParameterUnit::Stops => localizer.text("parameter-unit-stops").into(),
        ParameterUnit::Nits => localizer.text("parameter-unit-nits").into(),
        ParameterUnit::Unitless | ParameterUnit::Normalized | ParameterUnit::TimelineTime => {
            "".into()
        }
    };
    if unit.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({unit})")
    }
}

pub(in crate::app_ui::panels) fn audio_processor_parameter_decimals(step: Option<f64>) -> usize {
    match step {
        Some(step) if step >= 1.0 => 0,
        Some(step) if step >= 0.1 => 1,
        Some(step) if step >= 0.01 => 2,
        Some(_) => 3,
        None => 2,
    }
}

pub(in crate::app_ui::panels) fn audio_automation_curve_control(
    model: &AudioAutomationCurveModel,
    localizer: &Localizer,
) -> Box<dyn Widget> {
    let reset_label = localizer.text("parameter-reset-to-default");
    let action_model = model.clone();
    let menu_model = model.clone();
    let clipboard_model = model.clone();
    let clipboard_menu_model = model.clone();
    let clipboard_choices = [
        (
            mondrian_ui_widgets::CurveClipboardCommand::Cut,
            "command-edit-cut",
        ),
        (
            mondrian_ui_widgets::CurveClipboardCommand::Copy,
            "command-edit-copy",
        ),
        (
            mondrian_ui_widgets::CurveClipboardCommand::Paste,
            "command-edit-paste",
        ),
    ]
    .map(|(command, message)| (command, localizer.text(message), message));
    let menu_choices = [
        InterpolationType::Hold,
        InterpolationType::Linear,
        InterpolationType::Bezier,
        InterpolationType::AutoBezier,
        InterpolationType::ContinuousBezier,
    ]
    .into_iter()
    .map(|mode| {
        let message = keyframe_interpolation_message_id(mode);
        (mode, localizer.text(message), message)
    })
    .collect::<Vec<_>>();
    let mut preview_model = model.clone();
    let mut preview_origin = None;
    let pending_action = std::rc::Rc::new(std::cell::RefCell::new(None));
    let preview_action = pending_action.clone();
    let ids = model.keys.iter().map(|key| key.keyframe.as_ref().map(|key| key.id)).collect();
    let mut editor = CurveEditor::with_author_points(model.points(), model.value_axis)
        .with_time_axis(model.viewport.range)
        .with_frame_time_step(model.frame_time_step)
        .with_keyboard_help(
            localizer.text("curve-editor-name"),
            localizer.text(if !model.is_editable {
                "curve-editor-read-only-clipboard-keyboard-help"
            } else if model.current_author_time.is_ok() {
                "curve-editor-clipboard-keyboard-help"
            } else {
                "curve-editor-keyboard-help"
            }),
        )
        .with_view_key(
            serde_json::to_string(&(
                ParameterCurveGestureTarget::Audio { target: model.target.clone() },
                model
                    .time_context
                    .scope_occurrence
                    .map(|address| (address.clip_id, address.edit_id)),
            ))
            .ok(),
        )
        .with_keyframe_ids(ids)
        .with_selection_projection(model.selected_keyframe_ids.iter().copied())
        .with_tangents(model.tangents())
        .with_preview_projection(move |event| match event {
            CurveGestureEvent::Begin(_) => {
                preview_origin = Some(preview_model.source_curve.clone());
                None
            }
            CurveGestureEvent::Edit { edit, .. } => {
                let mut candidate_model = preview_model.clone();
                if let Some(origin) = &preview_origin {
                    candidate_model.source_curve = origin.clone();
                }
                *preview_action.borrow_mut() = None;
                let projection = crate::app_ui::audio_automation::preview_audio_curve_edit(
                    &mut candidate_model,
                    edit,
                )?;
                if candidate_model.source_curve == preview_model.source_curve {
                    return None;
                }
                preview_model = candidate_model;
                let display_points = projection.display_points;
                *preview_action.borrow_mut() = Some(projection.action);
                Some(CurvePreview {
                    virtual_boundaries: crate::app_ui::curve_tangents::virtual_boundary_points(
                        preview_model.source_curve.keyframes.iter().map(|key| key.time),
                        preview_model.viewport.range,
                        &display_points,
                    )?,
                    display_points,
                    tangents: preview_model.tangents(),
                    key_points: preview_model.key_points(),
                })
            }
            CurveGestureEvent::Cancel(_) => {
                if let Some(origin) = preview_origin.take() {
                    preview_model.source_curve = origin;
                }
                None
            }
            CurveGestureEvent::Finish(_) => {
                preview_origin = None;
                None
            }
        })
        .with_point_policies(model.point_policies())
        .with_display_points(model.display_points.clone())
        .on_clipboard(move |command, ids| {
            crate::app_ui::audio_automation::audio_curve_clipboard_action(
                &clipboard_model,
                command,
                ids,
            )
        })
        .with_selection_context_menu(move |ids| {
            let mut items = menu_choices
                .iter()
                .filter(|(mode, _, _)| {
                    let family = match mode {
                        InterpolationType::Hold => ParameterInterpolation::Hold,
                        InterpolationType::Linear => ParameterInterpolation::Linear,
                        _ => ParameterInterpolation::Bezier,
                    };
                    menu_model.allowed_interpolations.contains(&family)
                })
                .map(|(mode, label, message)| {
                    let action =
                        crate::app_ui::audio_automation::audio_automation_interpolations_action(
                            &menu_model,
                            ids,
                            *mode,
                        );
                    let checked = !ids.is_empty()
                        && ids.iter().all(|id| {
                            menu_model
                                .source_curve
                                .keyframes
                                .iter()
                                .find(|key| key.id == *id)
                                .is_some_and(|key| audio_keyframe_interpolation(key) == *mode)
                        });
                    MenuItem::new(label.clone(), action).with_message_id(*message).checked(checked)
                })
                .collect::<Vec<_>>();
            items.push(MenuItem::separator());
            items.extend(clipboard_choices.iter().map(|(command, label, message)| {
                MenuItem::new(
                    label.clone(),
                    crate::app_ui::audio_automation::audio_curve_clipboard_action(
                        &clipboard_menu_model,
                        *command,
                        ids,
                    ),
                )
                .with_message_id(*message)
            }));
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new(
                    reset_label.clone(),
                    crate::app_ui::audio_automation::audio_parameter_reset_action(&menu_model),
                )
                .with_message_id("parameter-reset-to-default"),
            );
            items
        })
        .editable(model.is_editable);
    if model.current_author_time.is_ok() {
        editor = editor
            .with_selection_deletion()
            .with_selection_time_movement()
            .with_selection_value_movement();
    }
    Box::new(editor.on_gesture(move |event| {
        match event {
            CurveGestureEvent::Begin(gesture_id) => Some(
                ParameterGestureAction::BeginCurve {
                    gesture_id,
                    target: ParameterCurveGestureTarget::Audio {
                        target: action_model.target.clone(),
                    },
                }
                .action(),
            ),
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
        }
    }))
}

pub(in crate::app_ui::panels) fn audio_processor_static_parameter_control(
    rack: &AudioProcessorRackModel,
    processor: &crate::app_ui::audio_processor_rack::AudioProcessorInstanceModel,
    parameter: &crate::app_ui::audio_processor_rack::AudioProcessorParameterModel,
    numeric: mondrian_core::automation::ParameterNumericContract,
    can_edit: bool,
    localizer: &Localizer,
) -> Box<dyn Widget> {
    let Some(static_value) = parameter.static_value else {
        // Native plain/display data never supplies the canonical author value.
        // A snapshot stays native-owned until the explicit one-shot adoption.
        let display = parameter.native_presentation.as_ref().and_then(|fact| {
            fact.value_bits.and(fact.display.clone()).or_else(|| {
                fact.author_value_bits
                    .map(f64::from_bits)
                    .filter(|value| value.is_finite())
                    .map(|value| {
                        let decimals = audio_processor_parameter_decimals(numeric.step);
                        format!("{value:.decimals$}")
                    })
            })
        });
        let text = display
            .as_ref()
            .map(|display| {
                format!(
                    "{} · {}",
                    localizer.text("audio-rack-native-controlled-parameter"),
                    display
                )
            })
            .unwrap_or_else(|| localizer.text("audio-rack-native-controlled-parameter"));
        let label = Box::new(Label::new(text).muted());
        if let Some(query) = parameter.native_query.as_ref().filter(|_| can_edit) {
            let action = crate::app::product_action::ProductAction::Audio(
                crate::app::product_action::AudioProductAction::QueryNativeParameter(query.clone()),
            )
            .into_external_action();
            let button = Button::new(localizer.text("audio-rack-query-native-parameter"))
                .with_control_inspection_key(audio_rack_control_inspection_key(
                    rack,
                    Some(processor),
                    "parameter-query-native",
                    AudioRackControlSubject::Parameter(&parameter.schema),
                ))
                .minimal()
                .on_click(Some(action));
            return Box::new(
                FlexContainer::row(vec![
                    FlexChild::flex(label, 1.0),
                    FlexChild::fixed(Box::new(button)),
                ])
                .with_gap(mondrian_ui_theme::current_theme().spacing.xs),
            );
        }
        let action = parameter.native_adoption.as_ref().filter(|_| can_edit).map(|edit| {
            crate::app::parameter_gesture::ParameterGestureAction::AdoptDisplayedNativeParameter {
                edit: edit.clone(),
            }
            .action()
        });
        let Some(action) = action else {
            return label;
        };
        let adopt = Button::new(localizer.text("audio-rack-adopt-displayed-value"))
            .with_control_inspection_key(audio_rack_control_inspection_key(
                rack,
                Some(processor),
                "parameter-adopt-displayed",
                AudioRackControlSubject::Parameter(&parameter.schema),
            ))
            .minimal()
            .on_click(Some(action));
        return Box::new(
            FlexContainer::row(vec![
                FlexChild::flex(label, 1.0),
                FlexChild::fixed(Box::new(adopt)),
            ])
            .with_gap(mondrian_ui_theme::current_theme().spacing.xs),
        );
    };
    let target = can_edit
        .then(|| {
            crate::app_ui::audio_processor_rack::static_parameter_target(rack, processor, parameter)
        })
        .flatten();
    let enabled = target.is_some();
    // Only the exact scalar owner is captured. Rack contents, route menus,
    // native observations, curves and old callbacks are not retained here.
    let action = move |value| audio_processor_set_static_parameter_action(target.as_ref()?, value);
    let mut control = if parameter.schema.value_type == PropertyValueType::Int {
        use crate::app_ui::audio_processor_rack::MAX_EXACT_AUDIO_INTEGER;
        let hard_min = numeric.hard_range.min.ceil().max(-MAX_EXACT_AUDIO_INTEGER) as i64;
        let hard_max = numeric.hard_range.max.floor().min(MAX_EXACT_AUDIO_INTEGER) as i64;
        let min = (numeric.soft_range.min.ceil() as i64).clamp(hard_min, hard_max);
        let max = (numeric.soft_range.max.floor() as i64).clamp(hard_min, hard_max).max(min);
        let step = numeric.step.map_or(1, |value| value.round().max(1.0) as i64);
        numeric_slider_input_control_with_hard_range(
            static_value as i64,
            min,
            max,
            hard_min,
            hard_max,
            Some(step),
            0,
            enabled,
            move |value: i64| action(value as f64),
        )
    } else {
        numeric_slider_input_control_with_hard_range(
            static_value,
            numeric.soft_range.min,
            numeric.soft_range.max,
            numeric.hard_range.min,
            numeric.hard_range.max,
            numeric.step,
            audio_processor_parameter_decimals(numeric.step),
            enabled,
            action,
        )
    };
    assign_numeric_control_inspection_key(
        control.as_mut(),
        audio_rack_control_inspection_key(
            rack,
            Some(processor),
            "parameter-slider",
            AudioRackControlSubject::Parameter(&parameter.schema),
        ),
    );
    control
}
