use super::*;

pub(in crate::app_ui::panels) fn audio_mixer_panel(
    model: &AudioMixerPanelModel,
    localizer: &Localizer,
) -> PropertyPanel {
    if let Some(message) = model.empty_message.as_deref().filter(|message| !message.is_empty()) {
        let (title, description) = message
            .split_once('\n')
            .map_or((message, ""), |(title, description)| (title, description));
        let mut panel = PropertyPanel::with_options(
            localizer.text("mixer-title"),
            PropertyPanelOptions {
                label_width: 0.0,
                control_gap: 0.0,
                row_height: 28.0,
                section_gap: 0.0,
                ..PropertyPanelOptions::default()
            },
        )
        .with_embedded_panel_chrome()
        .with_empty_state(title, description);
        if let Ok(icon) = AppIcon::Music.vector_icon() {
            panel = panel.with_empty_state_icon(icon);
        }
        return panel;
    }

    let mut panel = PropertyPanel::with_options(
        localizer.text("mixer-title"),
        PropertyPanelOptions {
            label_width: 104.0,
            control_gap: 8.0,
            row_height: 30.0,
            section_gap: 8.0,
            ..PropertyPanelOptions::default()
        },
    )
    .with_embedded_panel_chrome();

    let create_bus = audio_mixer_create_bus_action(model);
    let create_bus_label = model.next_bus_name.as_deref().map_or_else(
        || localizer.text("mixer-create-bus"),
        |name| localizer.format_text("mixer-create-named-bus", "name", name),
    );
    panel = panel.with_section(
        PropertySection::new(localizer.text("mixer-routing-graph")).with_row(PropertyRow::new(
            "Bus",
            Box::new(
                Button::new(create_bus_label).enabled(create_bus.is_some()).on_click(create_bus),
            ),
        )),
    );

    for channel in &model.channels {
        let kind = match channel.kind {
            AudioMixerChannelKind::Track => localizer.text("mixer-track"),
            AudioMixerChannelKind::Bus => localizer.text("mixer-bus"),
            AudioMixerChannelKind::ProgramOutput => localizer.text("mixer-program-output"),
        };
        let mut section = PropertySection::new(format!("{kind} · {}", channel.name));
        if let (Some(muted), mondrian_timeline::AudioChannelStripOwner::Track { track_id }) =
            (channel.track_muted, channel.owner)
        {
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-mute"),
                Box::new(
                    Checkbox::new("M", muted)
                        .on_change(move |value| audio_mixer_set_track_mute_action(track_id, value)),
                ),
            ));
        }
        if let (Some(soloed), mondrian_timeline::AudioChannelStripOwner::Track { track_id }) =
            (channel.track_soloed, channel.owner)
        {
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-solo"),
                Box::new(
                    Checkbox::new("S", soloed)
                        .on_change(move |value| audio_mixer_set_track_solo_action(track_id, value)),
                ),
            ));
        }
        section = section.with_row(PropertyRow::new(
            localizer.text("mixer-level"),
            Box::new(Label::new(audio_mixer_meter_label(channel, localizer)).muted()),
        ));
        let trim_label = format!("{} (dB)", localizer.text("mixer-input-trim"));
        section = section.with_row(PropertyRow::new(
            trim_label.clone(),
            audio_gain_scalar_control(
                channel.input_trim_db,
                audio_mixer_input_trim_target(channel),
                &trim_label,
            ),
        ));
        match channel.fader {
            AudioMixerGainModel::Static { value_db } => {
                let label = format!("{} (dB)", localizer.text("mixer-fader"));
                section = section.with_row(PropertyRow::new(
                    label.clone(),
                    audio_gain_scalar_control(value_db, audio_mixer_fader_target(channel), &label),
                ));
            }
            AudioMixerGainModel::Automated { keyframe_count } => {
                section = section.with_row(PropertyRow::new(
                    localizer.text("mixer-fader"),
                    Box::new(Label::new(mixer_automation_label(localizer, keyframe_count)).muted()),
                ));
            }
        }
        if let Some(automation) = &channel.fader_automation {
            section = section.with_row(
                PropertyRow::new(
                    localizer.text("mixer-fader-curve"),
                    audio_automation_curve_control(automation, localizer),
                )
                .with_height(118.0),
            );
        }
        if let Some(reason) = &channel.edit_disabled_reason {
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-read-only"),
                Box::new(Label::new(reason.clone()).muted()),
            ));
        }
        if channel.incoming_route_count > 0
            || matches!(
                channel.kind,
                AudioMixerChannelKind::Bus | AudioMixerChannelKind::ProgramOutput
            )
        {
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-incoming-routes"),
                Box::new(
                    Label::new(localizer.format_text(
                        "mixer-route-count",
                        "count",
                        &channel.incoming_route_count.to_string(),
                    ))
                    .muted(),
                ),
            ));
        }
        if matches!(channel.kind, AudioMixerChannelKind::Bus) {
            let rename_channel = channel.clone();
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-name"),
                Box::new(
                    TextInput::new(localizer.text("mixer-bus-name"))
                        .with_text(&channel.name)
                        .enabled(channel.is_editable)
                        .on_commit(move |name| {
                            audio_mixer_rename_bus_action(&rename_channel, name)
                        }),
                ),
            ));
        }
        if !channel.route_create_options.is_empty() {
            let items = channel
                .route_create_options
                .iter()
                .map(|option| {
                    MenuItem::new(
                        option.label.clone(),
                        audio_mixer_create_route_action(option),
                    )
                })
                .collect();
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-add-route"),
                Box::new(
                    Dropdown::new(localizer.text("mixer-choose-route"), items)
                        .with_max_visible_items(12),
                ),
            ));
        }
        if let Some(removal) = &channel.bus_removal {
            let action = audio_mixer_remove_bus_action(removal);
            let label = if removal.connected_route_count == 0 {
                localizer.text("mixer-remove-bus")
            } else {
                localizer.format_text(
                    "mixer-remove-bus-routes",
                    "count",
                    &removal.connected_route_count.to_string(),
                )
            };
            section = section.with_row(PropertyRow::new(
                "Bus",
                Box::new(Button::new(label).enabled(action.is_some()).on_click(action)),
            ));
            if let Some(reason) = &removal.edit_disabled_reason {
                section = section.with_row(PropertyRow::new(
                    localizer.text("mixer-remove-blocked"),
                    Box::new(Label::new(reason.clone()).muted()),
                ));
            }
        }
        panel = panel.with_section(section);
        for route in &channel.outbound_routes {
            let enabled_route = route.clone();
            let remove_action = audio_mixer_remove_route_action(route);
            let mut route_section =
                PropertySection::new(format!("Route · {}", route.destination_label))
                    .with_row(PropertyRow::new(
                        "Tap",
                        Box::new(Label::new(route.source_port_label.clone()).muted()),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("mixer-enabled"),
                        Box::new(
                            Checkbox::new(localizer.text("mixer-pass-signal"), route.enabled)
                                .enabled(route.is_editable)
                                .on_change(move |enabled| {
                                    audio_mixer_set_route_enabled_action(&enabled_route, enabled)
                                }),
                        ),
                    ));
            match route.gain {
                AudioMixerGainModel::Static { value_db } => {
                    let label = format!("{} (dB)", localizer.text("mixer-level"));
                    route_section = route_section.with_row(PropertyRow::new(
                        label.clone(),
                        audio_gain_scalar_control(
                            value_db,
                            audio_mixer_route_gain_target(route),
                            &label,
                        ),
                    ));
                }
                AudioMixerGainModel::Automated { keyframe_count } => {
                    route_section = route_section.with_row(PropertyRow::new(
                        localizer.text("mixer-level"),
                        Box::new(
                            Label::new(mixer_automation_label(localizer, keyframe_count)).muted(),
                        ),
                    ));
                }
            }
            if let Some(automation) = &route.gain_automation {
                route_section = route_section.with_row(
                    PropertyRow::new(
                        localizer.text("mixer-level-curve"),
                        audio_automation_curve_control(automation, localizer),
                    )
                    .with_height(118.0),
                );
            }
            route_section = route_section.with_row(PropertyRow::new(
                localizer.text("mixer-controls"),
                effect_icon_button(
                    AppIcon::Trash,
                    localizer.text("mixer-remove-route"),
                    localizer.text("mixer-remove-route-tooltip"),
                    remove_action.is_some(),
                    remove_action,
                ),
            ));
            let rewire_items = channel
                .route_create_options
                .iter()
                .filter_map(|option| {
                    audio_mixer_rewire_route_action(route, option)
                        .map(|action| MenuItem::new(option.label.clone(), action))
                })
                .collect::<Vec<_>>();
            if !rewire_items.is_empty() {
                route_section = route_section.with_row(PropertyRow::new(
                    localizer.text("mixer-rewire"),
                    Box::new(
                        Dropdown::new(localizer.text("mixer-choose-new-route"), rewire_items)
                            .with_max_visible_items(12),
                    ),
                ));
            }
            if let Some(reason) = &route.edit_disabled_reason {
                route_section = route_section.with_row(PropertyRow::new(
                    localizer.text("mixer-read-only"),
                    Box::new(Label::new(reason.clone()).muted()),
                ));
            }
            panel = panel.with_section(route_section);
        }
        panel = with_audio_processor_rack_sections(
            panel,
            &channel.processor_racks,
            channel.is_editable,
            localizer,
        );
    }
    panel
}

pub(in crate::app_ui::panels) fn audio_mixer_meter_label(
    channel: &crate::app_ui::audio_mixer::AudioMixerChannelModel,
    localizer: &Localizer,
) -> String {
    let Some(meter) = &channel.meter else {
        return localizer.text("mixer-meter-not-running");
    };
    let peak = meter
        .channels
        .iter()
        .map(|reading| reading.sample_peak_linear)
        .fold(0.0_f32, f32::max);
    let rms = meter.channels.iter().map(|reading| reading.rms_linear).fold(0.0_f64, f64::max);
    let clipped = meter.channels.iter().map(|reading| reading.clipped_sample_count).sum::<u64>();
    let invalid = meter
        .channels
        .iter()
        .map(|reading| reading.non_finite_sample_count)
        .sum::<u64>();
    let warning = match (clipped, invalid) {
        (0, 0) => String::new(),
        (clipped, 0) => format!(" · CLIP {clipped}"),
        (0, invalid) => localizer.format_text("mixer-meter-invalid", "count", &invalid.to_string()),
        (clipped, invalid) => format!(
            " · CLIP {clipped}{}",
            localizer.format_text("mixer-meter-invalid", "count", &invalid.to_string())
        ),
    };
    format!(
        "P {} · RMS {}{warning}",
        audio_meter_dbfs_label(f64::from(peak)),
        audio_meter_dbfs_label(rms),
    )
}

pub(in crate::app_ui::panels) fn mixer_automation_label(
    localizer: &Localizer,
    keyframe_count: usize,
) -> String {
    localizer.format_text(
        "mixer-automation-keyframes",
        "count",
        &keyframe_count.to_string(),
    )
}

pub(in crate::app_ui::panels) fn audio_meter_dbfs_label(linear: f64) -> String {
    if linear <= 0.0 {
        "−∞ dBFS".to_owned()
    } else {
        format!("{:.1} dBFS", 20.0 * linear.log10())
    }
}
