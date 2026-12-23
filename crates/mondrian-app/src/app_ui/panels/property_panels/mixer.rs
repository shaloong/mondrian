use super::*;
use crate::app_ui::audio_mixer::AudioMixerChannelModel;
use mondrian_ui_core::types::{LayoutConstraint, Point, Rect, Size, WidgetId};
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent};
use mondrian_ui_widgets::ScrollAxes;

// Keep fader and meter baselines identical for tracks, buses and main outputs.
// Only the controls below the bank depend on the expanded channel.
struct ChannelStrip {
    id: WidgetId,
    bounds: Rect,
    name: String,
    controls: [Box<dyn Widget>; 3],
    peaks: Vec<f32>,
    warning: bool,
    selected: bool,
}

impl ChannelStrip {
    fn new(channel: &AudioMixerChannelModel, selected: bool, localizer: &Localizer) -> Self {
        let spacing = &current_theme().spacing;
        let mut switches = Vec::new();
        if let mondrian_timeline::AudioChannelStripOwner::Track { track_id } = channel.owner {
            if let Some(muted) = channel.track_muted {
                switches.push(FlexChild::flex(
                    Box::new(
                        Button::new(localizer.text("mixer-mute"))
                            .minimal()
                            .active(muted)
                            .on_click(audio_mixer_set_track_mute_action(track_id, !muted)),
                    ),
                    1.0,
                ));
            }
            if let Some(soloed) = channel.track_soloed {
                switches.push(FlexChild::flex(
                    Box::new(
                        Button::new(localizer.text("mixer-solo"))
                            .minimal()
                            .active(soloed)
                            .on_click(audio_mixer_set_track_solo_action(track_id, !soloed)),
                    ),
                    1.0,
                ));
            }
        }
        let switch_row: Box<dyn Widget> = if switches.is_empty() {
            let kind = if channel.kind == AudioMixerChannelKind::Bus {
                "mixer-bus"
            } else {
                "mixer-program-output"
            };
            Box::new(Label::new(localizer.text(kind)).muted())
        } else {
            Box::new(
                FlexContainer::row(switches)
                    .with_gap(spacing.xs)
                    .with_align_items(AlignItems::Stretch),
            )
        };
        let fader: Box<dyn Widget> = match channel.fader {
            AudioMixerGainModel::Static { value_db } => audio_gain_pair(
                value_db,
                audio_mixer_fader_target(channel),
                &format!("{} (dB)", localizer.text("mixer-fader")),
                true,
            ),
            AudioMixerGainModel::Automated { keyframe_count } => Box::new(
                Label::new(mixer_automation_label(localizer, keyframe_count)).wrapped().muted(),
            ),
        };
        let arrow = if selected {
            AppIcon::CaretDown
        } else {
            AppIcon::CaretRight
        };
        let details = arrow
            .text_button_or_label(localizer.text("mixer-routing-details"))
            .minimal()
            .disclosure(selected)
            .active(selected)
            .on_click(DetailPage::Mixer(channel.source_sequence_id, channel.owner).action());
        let readings = channel.meter.as_ref().map_or(&[][..], |meter| meter.channels.as_slice());
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            name: channel.name.clone(),
            controls: [switch_row, fader, Box::new(details)],
            peaks: readings.iter().map(|r| r.sample_peak_linear).collect(),
            warning: readings
                .iter()
                .any(|r| r.non_finite_sample_count > 0 || r.clipped_sample_count > 0),
            selected,
        }
    }
}

impl Widget for ChannelStrip {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let spacing = &current_theme().spacing;
        let width = self.controls[2].measure(LayoutConstraint::LOOSE).width + spacing.sm * 2.0;
        constraint.constrain(Size::new(
            width.max(spacing.inspector_field_height * 3.5),
            spacing.inspector_field_height * 9.0,
        ))
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let spacing = &current_theme().spacing;
        let area = bounds.inset(spacing.sm, spacing.xs);
        let h = spacing.inspector_field_height.min(area.height / 4.0);
        self.controls[0].layout(Rect::new(area.x, area.y + h, area.width, h));
        let bottom = area.y + area.height - h;
        let top = area.y + h * 2.0 + spacing.sm;
        self.controls[1].layout(Rect::new(
            area.x,
            top,
            (area.width - spacing.icon_size - spacing.sm).max(0.0),
            (bottom - top - spacing.sm).max(0.0),
        ));
        self.controls[2].layout(Rect::new(area.x, bottom, area.width, h));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        for child in &mut self.controls {
            if child.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        let colors = &ctx.theme.colors;
        let spacing = &ctx.theme.spacing;
        let font = &ctx.theme.typography;
        let area = self.bounds.inset(spacing.sm, spacing.xs);
        let h = spacing.inspector_field_height.min(area.height / 4.0);
        let fill = if self.selected {
            colors.surface_2
        } else {
            colors.surface
        };
        ctx.encoder.draw_rect(self.bounds, fill, spacing.radius_md);
        let name =
            mondrian_ui_widgets::elide_text_to_width(&self.name, font.body.font_size, area.width);
        ctx.encoder.draw_text(
            &name,
            font.body.font_size,
            Point::new(area.x, area.y + (h - font.body.line_height) * 0.5),
            colors.foreground,
        );
        let top = area.y + 2.0 * h + spacing.sm;
        let height = (area.height - 4.0 * h - spacing.sm * 2.0).max(0.0);
        let lane_width = spacing.icon_size * 0.75;
        let x = area.x + area.width - lane_width;
        // Display the loudest sample in each half of a multichannel output.
        // Empty meters stay unlit until the engine publishes a complete block.
        for lane in 0..2 {
            let peak = self.peaks.iter().skip(lane).step_by(2).copied().fold(0.0_f32, f32::max);
            let level = ((20.0 * peak.max(0.001).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
            let width = (lane_width - spacing.border_standard) * 0.5;
            let left = x + lane as f32 * (width + spacing.border_standard);
            ctx.encoder.draw_rect(
                Rect::new(left, top, width, height),
                colors.border,
                spacing.radius_sm,
            );
            if level > 0.0 {
                let color = if self.warning || peak >= 1.0 {
                    colors.destructive
                } else if peak > 0.707 {
                    colors.warning
                } else {
                    colors.success
                };
                ctx.encoder.draw_rect(
                    Rect::new(left, top + height * (1.0 - level), width, height * level),
                    color,
                    spacing.radius_sm,
                );
            }
        }
        if self.warning {
            ctx.encoder.draw_rect(
                Rect::new(x, top - spacing.xs, lane_width, spacing.border_emphasis),
                colors.destructive,
                spacing.radius_sm,
            );
        }
        if self.controls[1].child_count() > 0 {
            ctx.encoder.draw_text(
                "dB",
                font.small.font_size,
                Point::new(
                    x - spacing.xs,
                    area.y + area.height - h * 1.5 - font.small.line_height * 0.5 - spacing.xs,
                ),
                colors.muted_foreground,
            );
        }
        for child in &self.controls {
            child.paint(ctx);
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        self.controls.len()
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.controls.get(index).map(|c| c.as_ref())
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        if let Some(control) = self.controls.get_mut(index) {
            Some(control.as_mut())
        } else {
            None
        }
    }
}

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

    let theme = current_theme();
    let spacing = &theme.spacing;
    let mut panel = PropertyPanel::with_options(
        localizer.text("mixer-title"),
        PropertyPanelOptions {
            label_width: spacing.inspector_field_height * 3.0,
            control_gap: spacing.sm,
            row_height: spacing.inspector_transform_row_height,
            margin: spacing.inspector_content_margin,
            section_gap: spacing.lg,
        },
    )
    .with_embedded_panel_chrome();

    let create_bus = audio_mixer_create_bus_action(model);
    let create_bus_label = model.next_bus_name.as_deref().map_or_else(
        || localizer.text("mixer-create-bus"),
        |name| localizer.format_text("mixer-create-named-bus", "name", name),
    );
    let add = AppIcon::Add
        .text_button_or_label(create_bus_label)
        .secondary()
        .enabled(create_bus.is_some())
        .on_click(create_bus);
    let toolbar = FlexContainer::row(vec![FlexChild::fixed(Box::new(add))])
        .with_justify_content(mondrian_ui_layout::JustifyContent::End);
    let strips = model
        .channels
        .iter()
        .map(|channel| {
            FlexChild::fixed(Box::new(ChannelStrip::new(
                channel,
                model.expanded == Some(channel.owner),
                localizer,
            )))
        })
        .collect();
    let bank = FlexContainer::row(strips)
        .with_gap(spacing.sm)
        .with_align_items(AlignItems::Stretch);
    let scroll = ScrollView::new(Some(Box::new(bank))).with_axes(ScrollAxes::Horizontal);
    panel.push_section(
        PropertySection::new("")
            .with_row(PropertyRow::new("", Box::new(toolbar)).with_label_width(0.0))
            .with_row(
                PropertyRow::new("", Box::new(scroll)).with_label_width(0.0).with_height(
                    spacing.inspector_field_height
                        * if model.expanded.is_some() { 7.0 } else { 9.0 }
                        + spacing.inspector_content_margin,
                ),
            ),
    );
    for channel in model.channels.iter().filter(|channel| model.expanded == Some(channel.owner)) {
        let kind = match channel.kind {
            AudioMixerChannelKind::Track => localizer.text("mixer-track"),
            AudioMixerChannelKind::Bus => localizer.text("mixer-bus"),
            AudioMixerChannelKind::ProgramOutput => localizer.text("mixer-program-output"),
        };
        let mut section = PropertySection::new(format!("{kind} · {}", channel.name));

        let trim_label = format!("{} (dB)", localizer.text("mixer-input-trim"));
        section = section.with_row(PropertyRow::new(
            trim_label.clone(),
            audio_gain_scalar_control(
                channel.input_trim_db,
                audio_mixer_input_trim_target(channel),
                &trim_label,
            ),
        ));
        section = section.with_row(PropertyRow::new(
            localizer.text("mixer-level"),
            Box::new(Label::new(audio_mixer_meter_label(channel, localizer)).muted()),
        ));
        if let Some(reason) = &channel.edit_disabled_reason {
            section = section.with_row(PropertyRow::new(
                localizer.text("mixer-read-only"),
                Box::new(Label::new(reason.clone()).muted()),
            ));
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
            let mut route_section = PropertySection::new(localizer.format_text(
                "mixer-route-heading",
                "destination",
                &route.destination_label,
            ))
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
