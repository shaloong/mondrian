use super::*;
use crate::app_ui::audio_mixer::AudioMixerChannelModel;
use mondrian_ui_core::types::{LayoutConstraint, Point, Rect, Size, WidgetId};
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent};
use mondrian_ui_widgets::ScrollAxes;
use std::cell::Cell;
use std::rc::Rc;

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
    bank_width: Option<Rc<Cell<f32>>>,
}

impl ChannelStrip {
    fn new(
        channel: &AudioMixerChannelModel,
        selected: bool,
        bank_width: Option<Rc<Cell<f32>>>,
        localizer: &Localizer,
    ) -> Self {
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
            bank_width,
        }
    }

    fn geometry(&self) -> (Rect, f32) {
        let spacing = &current_theme().spacing;
        let padding = if self.bounds.width < spacing.inspector_field_height * 3.25 {
            spacing.xs
        } else {
            spacing.sm
        };
        let area = self.bounds.inset(padding, spacing.xs);
        let h = spacing
            .inspector_field_height
            .min((area.height / 7.0).max(spacing.interact_height))
            .min(area.height / 4.0);
        (area, h)
    }
}

impl Widget for ChannelStrip {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let spacing = &current_theme().spacing;
        let width = self.bank_width.as_ref().map_or_else(
            || self.controls[2].measure(LayoutConstraint::LOOSE).width + spacing.xs * 2.0,
            |width| width.get(),
        );
        constraint.constrain(Size::new(
            width.max(spacing.inspector_field_height * 3.0 - spacing.xs),
            spacing.inspector_field_height * 9.0,
        ))
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let spacing = &current_theme().spacing;
        let (area, h) = self.geometry();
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
        let (area, h) = self.geometry();
        let fill = if self.selected {
            colors.surface_2
        } else if self.bank_width.is_none() {
            colors.surface
        } else {
            colors.muted
        };
        ctx.encoder.draw_rect(self.bounds, fill, spacing.radius_md);
        let name = mondrian_ui_widgets::elide_text_to_width(
            &self.name,
            font.body.font_size,
            (area.width - spacing.sm * 2.0).max(0.0),
        );
        ctx.encoder.draw_text(
            &name,
            font.body.font_size,
            Point::new(
                area.x + spacing.sm,
                area.y + (h - font.body.line_height) * 0.5,
            ),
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
                    colors.error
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
                colors.error,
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

// Keep the primary output outside the scroll view's paint and pointer clips.
// Other outputs, like buses, remain independently reachable in the bank.
struct MixerBank {
    id: WidgetId,
    bounds: Rect,
    tracks: ScrollView,
    output: Option<ChannelStrip>,
    track_count: usize,
    bank_width: Rc<Cell<f32>>,
}

impl MixerBank {
    fn new(model: &AudioMixerPanelModel, localizer: &Localizer) -> Self {
        // The projection preserves AudioProgram output order. The first output
        // is the main route for new tracks, regardless of its display name.
        let mut output = None;
        let mut strips = Vec::new();
        let bank_width = Rc::new(Cell::new(0.0));
        for channel in &model.channels {
            let pinned = output.is_none() && channel.kind == AudioMixerChannelKind::ProgramOutput;
            let strip = ChannelStrip::new(
                channel,
                model.expanded == Some(channel.owner),
                (!pinned).then(|| Rc::clone(&bank_width)),
                localizer,
            );
            if pinned {
                output = Some(strip);
            } else {
                strips.push(FlexChild::flex(Box::new(strip), 1.0));
            }
        }
        let track_count = strips.len();
        let row = FlexContainer::row(strips)
            .with_gap(current_theme().spacing.sm)
            .with_align_items(AlignItems::Stretch);
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            tracks: ScrollView::new(Some(Box::new(row))).with_axes(ScrollAxes::Horizontal),
            output,
            track_count,
            bank_width,
        }
    }
}

impl Widget for MixerBank {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let spacing = &current_theme().spacing;
        let preferred = Size::new(
            spacing.inspector_panel_width,
            spacing.inspector_field_height * 9.0,
        );
        if constraint.max.height >= f32::MAX {
            constraint.constrain(preferred)
        } else {
            constraint.constrain(Size::new(preferred.width, constraint.max.height))
        }
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let spacing = &current_theme().spacing;
        let n = self.track_count as f32;
        let gaps = self.track_count.saturating_sub(1) as f32 * spacing.sm;
        let separation = if self.output.is_some() && self.track_count > 0 {
            spacing.sm * 2.0
        } else {
            0.0
        };
        // Fit whole strips at both ends of the scroll range. The bank's row is
        // measured with unbounded width, so resolve its column width here first.
        let minimum = self.output.as_ref().map_or(spacing.inspector_field_height * 3.0, |output| {
            output.measure(LayoutConstraint::LOOSE).width
        });
        let pins = usize::from(self.output.is_some()) as f32;
        let room = (bounds.width - separation - pins * minimum).max(0.0);
        let slots = ((room + spacing.sm) / (minimum + spacing.sm)).floor().min(n);
        let free = bounds.width - separation - (slots - 1.0).max(0.0) * spacing.sm;
        let column = (free / (slots + pins).max(1.0))
            .min(spacing.inspector_field_height * 3.5)
            .max(minimum);
        let output_width = (pins * column).min(bounds.width);
        let width = (bounds.width - output_width - separation)
            .max(0.0)
            .min(n * spacing.inspector_field_height * 3.5 + gaps);
        self.bank_width
            .set(((width + spacing.sm) / slots.max(1.0) - spacing.sm).max(minimum));
        self.tracks.layout(Rect::new(bounds.x, bounds.y, width, bounds.height));
        if let Some(output) = &mut self.output {
            // Use the actual viewport so the faders stay level when a scrollbar appears.
            let height = self.tracks.child_hit_test_clip().map_or(bounds.height, |r| r.height);
            output.layout(Rect::new(
                bounds.x + bounds.width - output_width,
                bounds.y,
                output_width,
                height,
            ));
        }
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let Some(output) = &mut self.output
            && output.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        self.tracks.event(event, ctx)
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.tracks.paint(ctx);
        if let Some(output) = &self.output {
            ctx.push_clip(output.bounds);
            output.paint(ctx);
            ctx.pop_clip();
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        1 + usize::from(self.output.is_some())
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.tracks),
            1 => self.output.as_ref().map(|strip| strip as &dyn Widget),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.tracks),
            1 => self.output.as_mut().map(|strip| strip as &mut dyn Widget),
            _ => None,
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
            margin: spacing.md,
            section_gap: spacing.lg,
        },
    )
    .with_embedded_panel_chrome();

    let create_bus = audio_mixer_create_bus_action(model);
    let create_bus_label = localizer.text("mixer-create-bus");
    let add = AppIcon::Add
        .text_button_or_label(create_bus_label)
        .minimal()
        .enabled(create_bus.is_some())
        .on_click(create_bus);
    let toolbar = FlexContainer::row(vec![FlexChild::fixed(Box::new(add))])
        .with_justify_content(mondrian_ui_layout::JustifyContent::End);
    let bank_row =
        PropertyRow::new("", Box::new(MixerBank::new(model, localizer))).with_label_width(0.0);
    let bank_row = if model.expanded.is_some() {
        bank_row
            .with_height(spacing.inspector_field_height * 7.0 + spacing.inspector_content_margin)
    } else {
        // Keep the readout and routing action visible before scrolling the whole panel.
        bank_row.with_remaining_height(spacing.inspector_field_height * 6.0)
    };
    panel.push_section(
        PropertySection::new("")
            .with_row(
                PropertyRow::new("", Box::new(toolbar))
                    .with_label_width(0.0)
                    .with_height(spacing.inspector_field_height + spacing.xs),
            )
            .with_row(bank_row),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppState;
    use crate::app_ui::localization::AppUiLocale;
    use crate::app_ui::test_utils::{event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_timeline::sequence::Sequence;
    use mondrian_ui_core::types::{Modifiers, MouseButton};
    use mondrian_ui_core::widget::EventRequests;
    use std::cell::RefCell;

    fn model(localizer: &Localizer) -> AudioMixerPanelModel {
        let mut state = AppState::new();
        state.test_set_sequence(Some(Sequence::new("Mix")));
        AudioMixerPanelModel::from_app_state(&state, localizer)
    }

    #[test]
    fn primary_output_keeps_its_controls_and_action_when_other_channels_scroll() {
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        let localizer = Localizer::new(AppUiLocale::ZhCn).expect("locale");
        let mut model = model(&localizer);
        let main = model
            .channels
            .iter_mut()
            .find(|c| c.kind == AudioMixerChannelKind::ProgramOutput)
            .expect("main");
        main.name = "Stereo".into();
        let expected = DetailPage::Mixer(main.source_sequence_id, main.owner).action();
        let mut other = main.clone();
        other.name = "Main".into();
        other.owner = mondrian_timeline::AudioChannelStripOwner::ProgramOutput {
            output_id: mondrian_core::ProgramOutputId::new(),
        };
        model.channels.push(other);
        let mut bank = MixerBank::new(&model, &localizer);
        let bounds = Rect::new(40.0, 50.0, 290.0, 212.0);
        bank.layout(bounds);
        let pin = bank.output.as_ref().expect("pinned output");
        assert_eq!(pin.name, "Stereo");
        let fixed = pin.bounds;
        assert_eq!(fixed.x + fixed.width, bounds.x + bounds.width);
        let button = pin.controls[2].accessibility_bounds().expect("details");
        let viewport = bank.tracks.child_hit_test_clip().expect("bank viewport");
        assert_eq!(viewport.height, fixed.height);
        assert!(viewport.x + viewport.width < fixed.x);
        let actions = RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let (mut focus, mut shortcut, mut tooltip) = (DummyFocus, DummyShortcut, DummyTooltip);
        let mut requests = EventRequests::default();
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcut,
            &mut tooltip,
            &mut requests,
            &dispatch,
        );
        let modifiers = Modifiers::none();
        let wheel = |position| UiEvent::MouseWheel { delta: 1024.0, position, modifiers };
        assert_eq!(
            bank.event(&wheel(button.center()), &mut ctx),
            EventResult::Ignored
        );
        assert_eq!(bank.tracks.scroll_offset().x, 0.0);
        let point = Point::new(viewport.x + 10.0, viewport.y + 10.0);
        assert_eq!(bank.event(&wheel(point), &mut ctx), EventResult::Handled);
        assert!(bank.tracks.scroll_offset().x > 0.0);
        let pin = bank.output.as_ref().expect("pinned output");
        assert_eq!(pin.bounds, fixed);
        assert_eq!(pin.controls[2].accessibility_bounds(), Some(button));
        let position = button.center();
        let button = MouseButton::Left;
        bank.event(
            &UiEvent::MouseDown { position, button, modifiers },
            &mut ctx,
        );
        bank.event(&UiEvent::MouseUp { position, button, modifiers }, &mut ctx);
        assert_eq!(actions.borrow().as_slice(), &[expected]);
        bank.layout(Rect::new(0.0, 0.0, 900.0, 330.0));
        assert_eq!(bank.tracks.scroll_offset().x, 0.0);
        let pin = bank.output.as_ref().expect("pinned output");
        assert_eq!(pin.bounds.x + pin.bounds.width, 900.0);
        assert_eq!(pin.bounds.height, 330.0);
    }

    #[test]
    fn mixer_reserves_the_right_edge_in_both_locales_and_with_details_open() {
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        for locale in [AppUiLocale::ZhCn, AppUiLocale::EnUs] {
            let localizer = Localizer::new(locale).expect("locale");
            let mut model = model(&localizer);
            let main = model
                .channels
                .iter()
                .find(|c| c.kind == AudioMixerChannelKind::ProgramOutput)
                .expect("main")
                .owner;
            for expanded in [None, Some(main), Some(model.channels[0].owner)] {
                model.expanded = expanded;
                let mut bank = MixerBank::new(&model, &localizer);
                for width in [420.0, 288.0, 180.0, 540.0] {
                    bank.layout(Rect::new(0.0, 0.0, width, 210.0));
                    let main = bank.output.as_ref().expect("output");
                    assert_eq!(main.bounds.x + main.bounds.width, width);
                    assert!(main.bounds.width >= main.measure(LayoutConstraint::LOOSE).width);
                    let clip = bank.tracks.child_hit_test_clip().expect("clip");
                    assert!(clip.x + clip.width <= main.bounds.x);
                    assert_eq!(clip.height, main.bounds.height);
                    assert_eq!(
                        main.selected,
                        expanded == Some(model.channels.last().expect("main").owner)
                    );
                }
            }
        }
    }
}
