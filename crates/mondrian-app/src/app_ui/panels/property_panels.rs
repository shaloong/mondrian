//! Property-oriented Mixer and Inspector widget adapters.
//!
//! This deep Module owns widget construction and action lowering while the
//! parent panel Module retains aggregate projection and dock composition.

mod mixer;
pub(super) use mixer::*;
mod audio_rack;
pub(super) use audio_rack::*;

mod curves;
pub(super) use curves::*;

mod property_values;
pub(crate) use property_values::*;
mod layer;
pub(crate) use layer::update_inspector_layer_widgets;
mod title;
pub(crate) use title::update_inspector_title_widgets;

use super::*;
use crate::app::parameter_gesture::{
    ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
};
use crate::app::product_action::VisualMaskSetParticipationPayload;
use crate::app::ui_actions::visual_mask_set_participation_action;
use crate::app_ui::localization::keyframe_interpolation_message_id;
use crate::app_ui::mask_editor::{AnchorSelection, MaskEditorSetting, OverlayColor};
use mondrian_core::automation::AnimationChannelValue;
use mondrian_ui_widgets::CurveGestureEvent;
use mondrian_ui_widgets::{CurvePointTarget, CurvePreview, CurveTangent};

/// Traverse the retained Inspector subtree only, including any root container
/// leading to it. Presentation updates never enter another dock panel.
fn visit_inspector_widgets(widget: &mut dyn Widget, visit: &mut impl FnMut(&mut dyn Widget)) {
    if widget.panel_kind().is_some_and(|kind| kind != PanelKind::Inspector) {
        return;
    }
    visit(widget);
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child_mut(index) {
            visit_inspector_widgets(child, visit);
        }
    }
}

pub(in crate::app_ui) const TOGGLE_INSPECTOR_GROUP: &str = "inspector.toggle_group";

/// Optional controls for the current clip. Expansion is local to the inspector.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
pub(in crate::app_ui) enum InspectorGroup {
    QuickActions,
    Timing,
    Grade,
    AudioRouting(AudioComponentEditId),
    Fades(AudioComponentEditId),
    Automation(AudioComponentEditId),
}

impl InspectorGroup {
    fn is_open(self, model: &InspectorPanelModel) -> bool {
        let initial = match self {
            Self::Automation(id) => model.audio_components.iter().any(|part| {
                part.edit_id == id
                    && [&part.volume_automation, &part.pan_automation]
                        .into_iter()
                        .any(|curve| curve.as_ref().is_some_and(|curve| curve.is_automated()))
            }),
            _ => false,
        };
        initial != model.expanded.contains(&self)
    }

    fn header(self, model: &InspectorPanelModel, localizer: &Localizer) -> PropertyRow {
        let key = match self {
            Self::QuickActions => "inspector-quick-actions",
            Self::Timing => "inspector-timing",
            Self::Grade => "inspector-grade-graph",
            Self::AudioRouting(_) => "inspector-audio-routing",
            Self::Fades(_) => "inspector-audio-fades",
            Self::Automation(_) => "inspector-audio-automation",
        };
        let expanded = self.is_open(model);
        let icon = if expanded {
            AppIcon::CaretDown
        } else {
            AppIcon::CaretRight
        };
        let mut button =
            Button::new(localizer.text(key)).minimal().text_left().on_click(Action::Custom {
                namespace: crate::app::ui_actions::APP_SHELL_NAMESPACE.into(),
                name: TOGGLE_INSPECTOR_GROUP.into(),
                payload: serde_json::json!(self),
            });
        if let Ok(icon) = icon.vector_icon() {
            button = button.with_leading_icon(icon);
        }
        button.set_control_inspection_key(Some(format!("inspector.group.{self:?}")));
        PropertyRow::new("", Box::new(button)).with_label_width(0.0)
    }
}

fn inspector_form(localizer: &Localizer) -> PropertyPanel {
    let spacing = &current_theme().spacing;
    PropertyPanel::with_options(
        localizer.text("inspector-title"),
        PropertyPanelOptions {
            margin: spacing.inspector_content_margin,
            row_height: spacing.inspector_field_height,
            control_gap: spacing.sm,
            section_gap: spacing.md,
            ..PropertyPanelOptions::default()
        },
    )
    .with_min_control_width(spacing.inspector_field_height * 5.5)
    .with_row_gap(
        (spacing.inspector_transform_row_height - spacing.inspector_field_height).max(0.0),
    )
    .with_embedded_panel_chrome()
}

pub(in crate::app_ui) fn inspector_panel(
    model: &InspectorPanelModel,
    localizer: &Localizer,
) -> PropertyPanel {
    if let Some(transition) = &model.video_transition {
        let mut section = PropertySection::new(&transition.label);
        use inspector_groups::{InspectorEffectOwner, VisibleEffectRow};
        let owner = Some(InspectorEffectOwner::VideoTransition(
            transition.transition_id,
        ));
        if let Some(groups) = &transition.groups {
            for (depth, row) in groups.visible_rows() {
                let indent = inspector_group_indent(depth);
                match row {
                    VisibleEffectRow::Group { group, expanded, .. } => {
                        section.push_row(inspector_group_row(
                            localizer, group, expanded, owner, indent,
                        ));
                    }
                    VisibleEffectRow::Property(index) => {
                        push_transition_property_rows(
                            &mut section,
                            localizer,
                            transition,
                            &transition.properties[index],
                            model.is_editable,
                            indent,
                        );
                    }
                    VisibleEffectRow::Button { index, enabled } => {
                        section.push_row(inspector_button_row(
                            &transition.buttons[index],
                            model.is_editable && enabled,
                            owner,
                        ));
                    }
                }
            }
        } else {
            for button in &transition.buttons {
                section.push_row(inspector_button_row(button, model.is_editable, owner));
            }
            for property in &transition.properties {
                push_transition_property_rows(
                    &mut section,
                    localizer,
                    transition,
                    property,
                    model.is_editable,
                    0.0,
                );
            }
        }
        let mut panel = inspector_form(localizer).with_section(section);
        if let Some(reason) = &model.edit_disabled_reason {
            panel = panel.with_subtitle(reason.clone());
        }
        return panel;
    }
    let selected_clip = model.selected_clip;
    let has_target = selected_clip.is_some();
    let can_edit = has_target && model.is_editable;
    let subtitle = model.edit_disabled_reason.clone().unwrap_or_else(|| {
        localizer.text(if has_target {
            "inspector-selected-clip"
        } else {
            "inspector-no-clip-selected"
        })
    });
    if let Some(message) = &model.empty_message {
        let message = localizer.message(message);
        let (title, description) =
            message.split_once('\n').map_or((message.as_str(), ""), |(title, description)| {
                (title, description)
            });
        let mut panel = PropertyPanel::with_options(
            localizer.text("inspector-title"),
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
        if let Ok(icon) = AppIcon::Info.vector_icon() {
            panel = panel.with_empty_state_icon(icon);
        }
        return panel;
    }
    let mut panel = inspector_form(localizer).with_subtitle(subtitle);
    if model.layer.is_some() {
        panel = panel.with_section(layer::layer_section(model, localizer, can_edit));
    } else {
        panel = panel.with_section(
            PropertySection::new(localizer.text("inspector-clip-style"))
                .with_row(layer::enabled_row(model, localizer, can_edit)),
        );
    }

    if !model.clip_properties.is_empty() {
        panel = panel.with_section(title::title_section(model, localizer, can_edit));
    }

    if !model.audio_components.is_empty() {
        for (index, component) in model.audio_components.iter().enumerate() {
            let edit_id = component.edit_id;
            let original_pan = component.pan;
            let volume_static_editable = can_edit
                && component.volume_automation.as_ref().is_none_or(|curve| !curve.is_automated());
            let pan_static_editable = can_edit
                && component.pan_automation.as_ref().is_none_or(|curve| !curve.is_automated());
            let section_title = if model.audio_components.len() == 1 {
                localizer.text("inspector-audio-component")
            } else {
                localizer.format_text(
                    "inspector-audio-component-numbered",
                    "number",
                    &(index + 1).to_string(),
                )
            };
            let mut section = PropertySection::new(section_title)
                .with_row(
                    PropertyRow::new(
                        "",
                        Box::new(
                            Checkbox::new(
                                localizer.text("inspector-audio-in-mix"),
                                component.enabled,
                            )
                            .enabled(can_edit)
                            .on_change(move |value| {
                                audio_component_mutation_action(
                                    selected_clip,
                                    edit_id,
                                    AudioComponentMutation::SetEnabled { value },
                                )
                            }),
                        ),
                    )
                    .with_label_width(0.0),
                )
                .with_row(PropertyRow::new(
                    localizer.text("inspector-audio-volume"),
                    numeric_slider_input_control_with_hard_range(
                        component.volume_db,
                        -60.0,
                        12.0,
                        AUDIO_GAIN_DB_MIN,
                        AUDIO_GAIN_DB_MAX,
                        Some(0.1),
                        1,
                        volume_static_editable,
                        move |value| {
                            audio_component_mutation_action(
                                selected_clip,
                                edit_id,
                                AudioComponentMutation::SetVolumeDb { value },
                            )
                        },
                    ),
                ))
                .with_row(PropertyRow::new(
                    localizer.text("inspector-audio-pan"),
                    numeric_slider_input_control(
                        original_pan * 100.0,
                        -100.0,
                        100.0,
                        Some(1.0),
                        0,
                        pan_static_editable,
                        move |value| {
                            inspector_audio_pan_action(selected_clip, edit_id, original_pan, value)
                        },
                    ),
                ));
            let automation_group = InspectorGroup::Automation(edit_id);
            if component.volume_automation.is_some() || component.pan_automation.is_some() {
                section.push_row(automation_group.header(model, localizer));
            }
            if automation_group.is_open(model) {
                if let Some(automation) = &component.volume_automation {
                    section = section.with_row(
                        PropertyRow::new(
                            localizer.text("inspector-audio-volume-curve"),
                            audio_automation_curve_control(automation, localizer),
                        )
                        .with_height(118.0),
                    );
                }
                if let Some(automation) = &component.pan_automation {
                    section = section.with_row(
                        PropertyRow::new(
                            localizer.text("inspector-audio-pan-curve"),
                            audio_automation_curve_control(automation, localizer),
                        )
                        .with_height(118.0),
                    );
                }
            }
            let routing = InspectorGroup::AudioRouting(edit_id);
            section.push_row(routing.header(model, localizer));
            if routing.is_open(model) {
                let source_items = component
                    .source_options
                    .iter()
                    .map(|option| {
                        let mut item = MenuItem::new(
                            option.label.clone(),
                            inspector_audio_source_action(
                                selected_clip,
                                edit_id,
                                option.source.clone(),
                            ),
                        )
                        .checked(option.selected);
                        if !option.selectable {
                            item = item.disabled();
                        }
                        item
                    })
                    .collect::<Vec<_>>();
                let source_enabled = can_edit && !source_items.is_empty();
                section = section.with_row(PropertyRow::new(
                    localizer.text("inspector-audio-logical-source"),
                    Box::new(
                        Dropdown::new(component.source_label.clone(), source_items)
                            .with_max_visible_items(8)
                            .enabled(source_enabled),
                    ),
                ));

                if let Some(binding) = &component.binding {
                    let mut binding_items = vec![
                        MenuItem::new(
                            localizer.text("inspector-audio-reprobe-file"),
                            inspector_audio_refresh_action(binding.asset_id),
                        ),
                        MenuItem::separator(),
                    ];
                    binding_items.extend(binding.options.iter().map(|option| {
                        MenuItem::new(
                            option.label.clone(),
                            inspector_audio_rebind_action(
                                binding.asset_id,
                                binding.component_id,
                                option.stream_index,
                            ),
                        )
                        .checked(option.selected)
                    }));
                    let binding_enabled = can_edit;
                    section = section.with_row(PropertyRow::new(
                        localizer.text("inspector-audio-stream-binding"),
                        Box::new(
                            Dropdown::new(binding.label.clone(), binding_items)
                                .with_max_visible_items(8)
                                .enabled(binding_enabled),
                        ),
                    ));
                }
                section = with_audio_channel_mapping_rows(
                    section,
                    selected_clip,
                    edit_id,
                    &component.channel_mapping,
                    can_edit,
                    localizer,
                );
            }
            let fades = InspectorGroup::Fades(edit_id);
            section.push_row(fades.header(model, localizer));
            if fades.is_open(model) {
                let original_fade_in = component.fade_in;
                let original_fade_out = component.fade_out;
                let max_fade_seconds = component.clip_duration.to_f64().max(0.0);
                let fade_in_curve =
                    component.fade_in.map(|fade| fade.curve).unwrap_or(AudioFadeCurve::EqualPower);
                let fade_out_curve =
                    component.fade_out.map(|fade| fade.curve).unwrap_or(AudioFadeCurve::EqualPower);
                let fade_in_seconds =
                    component.fade_in.map(|fade| fade.duration.to_f64()).unwrap_or(0.0);
                let fade_out_seconds =
                    component.fade_out.map(|fade| fade.duration.to_f64()).unwrap_or(0.0);
                section = section
                    .with_row(PropertyRow::new(
                        localizer.text("inspector-audio-fade-in"),
                        numeric_slider_input_control(
                            fade_in_seconds,
                            0.0,
                            max_fade_seconds,
                            Some(0.01),
                            3,
                            can_edit,
                            move |value| {
                                inspector_audio_fade_duration_action(
                                    selected_clip,
                                    edit_id,
                                    true,
                                    value,
                                    original_fade_in,
                                )
                            },
                        ),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("inspector-audio-fade-in-curve"),
                        Box::new(
                            Dropdown::new(
                                audio_fade_curve_label(fade_in_curve, localizer),
                                audio_fade_curve_items(
                                    selected_clip,
                                    edit_id,
                                    true,
                                    component.fade_in,
                                    localizer,
                                ),
                            )
                            .enabled(can_edit && component.fade_in.is_some()),
                        ),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("inspector-audio-fade-out"),
                        numeric_slider_input_control(
                            fade_out_seconds,
                            0.0,
                            max_fade_seconds,
                            Some(0.01),
                            3,
                            can_edit,
                            move |value| {
                                inspector_audio_fade_duration_action(
                                    selected_clip,
                                    edit_id,
                                    false,
                                    value,
                                    original_fade_out,
                                )
                            },
                        ),
                    ))
                    .with_row(PropertyRow::new(
                        localizer.text("inspector-audio-fade-out-curve"),
                        Box::new(
                            Dropdown::new(
                                audio_fade_curve_label(fade_out_curve, localizer),
                                audio_fade_curve_items(
                                    selected_clip,
                                    edit_id,
                                    false,
                                    component.fade_out,
                                    localizer,
                                ),
                            )
                            .enabled(can_edit && component.fade_out.is_some()),
                        ),
                    ));
            }
            panel = panel.with_section(section);
        }
    }

    panel = with_audio_processor_rack_sections(
        panel,
        &model.audio_processor_racks,
        can_edit,
        localizer,
    );

    if let Some(actions) = &model.clip_actions {
        let group = InspectorGroup::QuickActions;
        let mut section = PropertySection::new("").with_row(group.header(model, localizer));
        if group.is_open(model) {
            for (index, (title, action, enabled)) in actions.buttons.iter().enumerate() {
                let button = Button::new(title.clone())
                    .with_control_inspection_key(Some(format!(
                        "inspector.actions.{}.{index}",
                        actions.owner
                    )))
                    .secondary()
                    .on_click(action.clone())
                    .enabled(*enabled && can_edit);
                section.push_row(PropertyRow::new("", Box::new(button)).with_label_width(0.0));
            }
        }
        panel = panel.with_section(section);
    }

    let timing = InspectorGroup::Timing;
    let mut timing_section = PropertySection::new("").with_row(timing.header(model, localizer));
    if timing.is_open(model) {
        let timeline_time_base = model.timeline_time_base;
        timing_section = timing_section
            .with_row(PropertyRow::new(
                localizer.text("inspector-in-point"),
                numeric_slider_input_control(
                    model.in_frame,
                    0.0,
                    model.max_frame,
                    Some(1.0),
                    0,
                    can_edit,
                    move |value| {
                        inspector_timing_action(
                            selected_clip,
                            TimelineTrimPayloadEdge::In,
                            value,
                            timeline_time_base,
                        )
                    },
                ),
            ))
            .with_row(PropertyRow::new(
                localizer.text("inspector-out-point"),
                numeric_slider_input_control(
                    model.out_frame,
                    0.0,
                    model.max_frame,
                    Some(1.0),
                    0,
                    can_edit,
                    move |value| {
                        inspector_timing_action(
                            selected_clip,
                            TimelineTrimPayloadEdge::Out,
                            value,
                            timeline_time_base,
                        )
                    },
                ),
            ));
        if let Some(source_timing) = model.source_timing {
            match source_timing.mode {
                InspectorSourceTimingMode::Rate { rate_percent } => {
                    let rate_enabled = can_edit && source_timing.can_set_rate;
                    timing_section = timing_section.with_row(PropertyRow::new(
                        localizer.text("inspector-speed"),
                        numeric_slider_input_control_with_hard_range(
                            rate_percent,
                            -400.0,
                            400.0,
                            -10_000.0,
                            10_000.0,
                            Some(0.01),
                            2,
                            rate_enabled,
                            move |value| inspector_rate_action(selected_clip, value),
                        ),
                    ));
                }
                InspectorSourceTimingMode::Hold => {
                    timing_section = timing_section.with_row(PropertyRow::new(
                        localizer.text("inspector-source-time"),
                        Box::new(Label::new(localizer.text("inspector-hold")).muted()),
                    ));
                    let rate_enabled = can_edit && source_timing.can_set_rate;
                    timing_section = timing_section.with_row(PropertyRow::new(
                        localizer.text("inspector-resume-speed"),
                        numeric_slider_input_control_with_hard_range(
                            100.0,
                            1.0,
                            400.0,
                            0.01,
                            10_000.0,
                            Some(0.01),
                            2,
                            rate_enabled,
                            move |value| inspector_rate_action(selected_clip, value),
                        ),
                    ));
                }
            }
            if source_timing.supports_picture_hold {
                let freeze_target = source_timing.freeze_at_playhead;
                let label = match (source_timing.mode, freeze_target) {
                    (_, None) => "inspector-place-playhead-in-clip",
                    (InspectorSourceTimingMode::Hold, Some(_)) => "inspector-update-hold-frame",
                    _ => "inspector-create-hold-frame",
                };
                timing_section = timing_section.with_row(PropertyRow::new(
                    localizer.text("inspector-freeze-frame"),
                    Box::new(
                        Button::new(localizer.text(label))
                            .enabled(can_edit && freeze_target.is_some())
                            .on_click(inspector_hold_action(selected_clip, freeze_target)),
                    ),
                ));
            }
        }
    }
    panel = panel.with_section(timing_section);

    if selected_clip.is_some_and(|selection| selection.is_video_track) {
        let shapes = [
            (
                "mask-shape-rectangle",
                AppIcon::Rectangle,
                MaskShape::default(),
            ),
            (
                "mask-shape-ellipse",
                AppIcon::Circle,
                MaskShape::Ellipse {
                    center: glam::Vec2::splat(0.5),
                    radii: glam::Vec2::splat(0.35),
                },
            ),
            (
                "mask-shape-bezier",
                AppIcon::Pen,
                default_bezier_power_window(),
            ),
        ]
        .into_iter()
        .map(|(key, icon, shape)| {
            let item = MenuItem::new(
                localizer.text(key),
                inspector_add_mask_action(selected_clip, shape),
            );
            match icon.vector_icon() {
                Ok(icon) => item.with_icon(icon),
                Err(_) => item,
            }
        })
        .collect();
        panel.push_section(
            PropertySection::new(localizer.text("mask-section")).with_row(
                PropertyRow::new(
                    "",
                    Box::new(
                        Dropdown::new(localizer.text("mask-add-shape"), shapes).enabled(can_edit),
                    ),
                )
                .with_label_width(0.0),
            ),
        );
    }

    for (index, mask) in model.masks.iter().enumerate() {
        let mask_id = mask.mask_id;
        let mask_can_edit = can_edit && !mask.locked;
        let can_move_up = mask_can_edit && index > 0;
        let can_move_down = mask_can_edit && index + 1 < model.masks.len();
        let shape_items = vec![
            MenuItem::new(
                localizer.text("mask-shape-rectangle"),
                inspector_mask_shape_action(selected_clip, mask_id, MaskShape::default()),
            ),
            MenuItem::new(
                localizer.text("mask-shape-ellipse"),
                inspector_mask_shape_action(
                    selected_clip,
                    mask_id,
                    MaskShape::Ellipse {
                        center: glam::Vec2::splat(0.5),
                        radii: glam::Vec2::splat(0.4),
                    },
                ),
            ),
            MenuItem::new(
                localizer.text("mask-shape-bezier"),
                inspector_mask_shape_action(selected_clip, mask_id, default_bezier_power_window()),
            ),
        ];
        let mut section = PropertySection::new(mask.label.clone())
            .selected(model.selected_mask_id == Some(mask_id))
            .on_select(inspector_mask_select_action(selected_clip, mask_id))
            .with_row(PropertyRow::new(
                localizer.text("mask-controls"),
                Box::new(
                    FlexContainer::row(vec![
                        FlexChild::flex(
                            Box::new(
                                Checkbox::new(localizer.text("mask-enabled"), mask.enabled)
                                    .enabled(can_edit)
                                    .on_change(move |enabled| {
                                        inspector_mask_enabled_action(
                                            selected_clip,
                                            mask_id,
                                            enabled,
                                        )
                                    }),
                            ),
                            1.0,
                        ),
                        FlexChild::fixed(effect_icon_button(
                            AppIcon::CaretUp,
                            localizer.text("mask-move-up"),
                            localizer.text("mask-move-up-tooltip"),
                            can_move_up,
                            can_move_up
                                .then(|| {
                                    inspector_reorder_mask_action(
                                        selected_clip,
                                        mask_id,
                                        MaskRelativePlacement::Before(
                                            model.masks[index - 1].mask_id,
                                        ),
                                    )
                                })
                                .flatten(),
                        )),
                        FlexChild::fixed(effect_icon_button(
                            AppIcon::CaretDown,
                            localizer.text("mask-move-down"),
                            localizer.text("mask-move-down-tooltip"),
                            can_move_down,
                            can_move_down
                                .then(|| {
                                    inspector_reorder_mask_action(
                                        selected_clip,
                                        mask_id,
                                        MaskRelativePlacement::After(
                                            model.masks[index + 1].mask_id,
                                        ),
                                    )
                                })
                                .flatten(),
                        )),
                        FlexChild::fixed(effect_icon_button(
                            AppIcon::Trash,
                            localizer.text("mask-remove"),
                            localizer.text("mask-remove-tooltip"),
                            mask_can_edit,
                            inspector_remove_mask_action(selected_clip, mask_id),
                        )),
                    ])
                    .with_gap(8.0),
                ),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-lock"),
                Box::new(
                    Checkbox::new(localizer.text("mask-lock-editing"), mask.locked)
                        .enabled(can_edit)
                        .on_change(move |locked| {
                            inspector_mask_locked_action(selected_clip, mask_id, locked)
                        }),
                ),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-participation"),
                Box::new(mask_participation_control(
                    localizer,
                    mask,
                    selected_clip,
                    mask_can_edit,
                )),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-shape"),
                Box::new(
                    Dropdown::new(localizer.text(mask.shape_kind.message_id()), shape_items)
                        .enabled(mask_can_edit),
                ),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-shape-animation"),
                Box::new(
                    Checkbox::new(
                        localizer.text("mask-keyframes"),
                        mask.shape_animation_enabled,
                    )
                    .enabled(mask_can_edit)
                    .on_change(move |enabled| {
                        inspector_mask_shape_animation_action(selected_clip, mask_id, enabled)
                    }),
                ),
            ));
        if let Some((target, settings)) =
            model.mask_editor.filter(|(target, _)| target.mask_id == mask_id)
        {
            section =
                with_mask_editor_controls(section, mask.shape_kind, target, settings, localizer);
        }
        let tracking_active = mask.tracking_status.as_ref().is_some_and(|status| {
            matches!(
                status.phase,
                crate::app::visual_tracking::VisualTrackingPhase::Queued
                    | crate::app::visual_tracking::VisualTrackingPhase::Analyzing
                    | crate::app::visual_tracking::VisualTrackingPhase::Canceling
            )
        });
        let tracking_items = [
            (
                "mask-track-object-forward",
                MaskTrackingModel::ObjectTranslation,
                MaskTrackingDirection::Forward,
            ),
            (
                "mask-track-object-backward",
                MaskTrackingModel::ObjectTranslation,
                MaskTrackingDirection::Backward,
            ),
            (
                "mask-track-object-both",
                MaskTrackingModel::ObjectTranslation,
                MaskTrackingDirection::Both,
            ),
            (
                "mask-track-planar-forward",
                MaskTrackingModel::PlanarHomography,
                MaskTrackingDirection::Forward,
            ),
            (
                "mask-track-planar-backward",
                MaskTrackingModel::PlanarHomography,
                MaskTrackingDirection::Backward,
            ),
            (
                "mask-track-planar-both",
                MaskTrackingModel::PlanarHomography,
                MaskTrackingDirection::Both,
            ),
        ]
        .into_iter()
        .map(|(message_id, tracking_model, direction)| {
            MenuItem::new(
                localizer.text(message_id),
                inspector_mask_start_tracking_action(
                    selected_clip,
                    mask_id,
                    tracking_model,
                    direction,
                ),
            )
        })
        .collect();
        section = section
            .with_row(PropertyRow::new(
                localizer.text("mask-tracking"),
                Box::new(
                    Dropdown::new(localizer.text("mask-select-tracking"), tracking_items)
                        .enabled(mask_can_edit && !tracking_active),
                ),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-tracking-status"),
                Box::new(Label::new(inspector_tracking_status_label(mask, localizer)).muted()),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-tracking-controls"),
                Box::new(
                    FlexContainer::row(vec![
                        FlexChild::flex(
                            Box::new(
                                Button::new(localizer.text("mask-cancel"))
                                    .enabled(tracking_active)
                                    .on_click(inspector_mask_cancel_tracking_action(
                                        selected_clip,
                                        mask_id,
                                    )),
                            ),
                            1.0,
                        ),
                        FlexChild::flex(
                            Box::new(
                                Button::new(localizer.text("mask-recompute"))
                                    .enabled(
                                        mask_can_edit
                                            && mask.has_tracking_recipe
                                            && !tracking_active,
                                    )
                                    .on_click(inspector_mask_recompute_tracking_action(
                                        selected_clip,
                                        mask_id,
                                    )),
                            ),
                            1.0,
                        ),
                    ])
                    .with_gap(6.0),
                ),
            ));
        for property in &mask.properties {
            section = section.with_row(mask_property_row(
                localizer,
                property,
                mask_can_edit,
                selected_clip,
                mask_id,
            ));
        }
        panel = panel.with_section(section);
    }

    let grade = &model.grade;
    let mut grade_section =
        PropertySection::new("").with_row(InspectorGroup::Grade.header(model, localizer));
    if InspectorGroup::Grade.is_open(model) {
        grade_section = grade_section.with_row(PropertyRow::new(
            localizer.text("inspector-grade-clip"),
            Box::new(
                Button::new(
                    grade
                        .clip_grade
                        .clone()
                        .unwrap_or_else(|| localizer.text("inspector-grade-create")),
                )
                .enabled(grade.create_clip_grade_action.is_some())
                .on_click(grade.create_clip_grade_action.clone()),
            ),
        ));
        if let Some(group) = &grade.group {
            grade_section = grade_section.with_row(PropertyRow::new(
                localizer.text("inspector-grade-group"),
                Box::new(Label::new(group.clone()).muted()),
            ));
        }
        if grade.group_pre_grade.is_some() || grade.group_post_grade.is_some() {
            let identity = localizer.text("inspector-grade-identity");
            grade_section = grade_section.with_row(PropertyRow::new(
                localizer.text("inspector-grade-pre-post"),
                Box::new(
                    Label::new(format!(
                        "{} → {}",
                        grade.group_pre_grade.as_deref().unwrap_or(&identity),
                        grade.group_post_grade.as_deref().unwrap_or(&identity)
                    ))
                    .muted(),
                ),
            ));
        }
        if let Some(timeline_grade) = &grade.timeline_grade {
            grade_section = grade_section.with_row(PropertyRow::new(
                localizer.text("inspector-grade-timeline"),
                Box::new(Label::new(timeline_grade.clone()).muted()),
            ));
        }
        if let Some(version) = &grade.active_version {
            grade_section = grade_section.with_row(PropertyRow::new(
                localizer.text("inspector-grade-version-nodes"),
                Box::new(
                    Label::new(localizer.format(
                        "inspector-grade-summary",
                        Some(&{
                            let mut args = fluent_bundle::FluentArgs::new();
                            args.set("version", version.as_str());
                            args.set("versions", grade.version_count as i64);
                            args.set("nodes", grade.node_count as i64);
                            args
                        }),
                    ))
                    .muted(),
                ),
            ));
        }
        if grade.clip_definition_id.is_some() {
            let items = grade
                .add_node_actions
                .iter()
                .map(|item| MenuItem::new(item.label.clone(), item.action.clone()))
                .collect();
            let enabled = !grade.add_node_actions.is_empty();
            grade_section = grade_section.with_row(PropertyRow::new(
                localizer.text("inspector-grade-add-node"),
                Box::new(
                    Dropdown::new(
                        localizer.text("inspector-grade-add-node-placeholder"),
                        items,
                    )
                    .enabled(enabled),
                ),
            ));
        }
    }
    if grade.create_clip_grade_action.is_some()
        || grade.clip_grade.is_some()
        || grade.group.is_some()
        || grade.timeline_grade.is_some()
        || grade.active_version.is_some()
        || grade.clip_definition_id.is_some()
        || grade.group_pre_grade.is_some()
        || grade.group_post_grade.is_some()
    {
        panel.push_section(grade_section);
    }

    if !model.effects.is_empty() {
        for (index, effect) in model.effects.iter().enumerate() {
            let effect_id = effect.effect_id;
            let can_move_up = can_edit && index > 0;
            let can_move_down = can_edit && index + 1 < model.effects.len();
            let mut section = PropertySection::new(effect.label.clone())
                .selected(model.selected_effect_id == Some(effect_id))
                .on_select(inspector_effect_select_action(selected_clip, effect_id))
                .with_row(PropertyRow::new(
                    localizer.text("inspector-effect-controls"),
                    crate::app_ui::native_visual_gui_section::wrap_section(
                        effect.native_gui_controller.as_ref(),
                        Box::new(
                            FlexContainer::row(vec![
                                FlexChild::flex(
                                    Box::new(
                                        Checkbox::new(
                                            localizer.text("inspector-enabled"),
                                            effect.enabled,
                                        )
                                        .enabled(can_edit)
                                        .on_change(
                                            move |enabled| {
                                                inspector_effect_enabled_action(
                                                    selected_clip,
                                                    effect_id,
                                                    enabled,
                                                )
                                            },
                                        ),
                                    ),
                                    1.0,
                                ),
                                FlexChild::fixed(effect_icon_button(
                                    AppIcon::CaretUp,
                                    localizer.text("inspector-effect-move-up"),
                                    localizer.text("inspector-effect-move-up-tooltip"),
                                    can_move_up,
                                    can_move_up
                                        .then(|| {
                                            inspector_reorder_effect_action(
                                                selected_clip,
                                                effect_id,
                                                EffectRelativePlacement::Before(
                                                    model.effects[index - 1].effect_id,
                                                ),
                                            )
                                        })
                                        .flatten(),
                                )),
                                FlexChild::fixed(effect_icon_button(
                                    AppIcon::CaretDown,
                                    localizer.text("inspector-effect-move-down"),
                                    localizer.text("inspector-effect-move-down-tooltip"),
                                    can_move_down,
                                    can_move_down
                                        .then(|| {
                                            inspector_reorder_effect_action(
                                                selected_clip,
                                                effect_id,
                                                EffectRelativePlacement::After(
                                                    model.effects[index + 1].effect_id,
                                                ),
                                            )
                                        })
                                        .flatten(),
                                )),
                                FlexChild::fixed(effect_icon_button(
                                    AppIcon::Trash,
                                    localizer.text("inspector-effect-remove"),
                                    localizer.text("inspector-effect-remove-tooltip"),
                                    can_edit,
                                    inspector_remove_effect_row_action(selected_clip, effect_id),
                                )),
                            ])
                            .with_gap(8.0),
                        ),
                    ),
                ));
            if effect.has_image_inputs {
                let action = selected_clip.map(|selection| {
                    crate::app_ui::effect_image_inputs_dialog::open_action(
                        VisualEffectTargetPayload { clip_id: selection.clip_id, effect_id },
                    )
                });
                section = section.with_row(PropertyRow::new(
                    localizer.text("effect-image-inputs-title"),
                    Box::new(
                        Button::new(localizer.text("effect-image-inputs-edit"))
                            .enabled(can_edit && action.is_some())
                            .on_click(action),
                    ),
                ));
            }
            if let Some(status) = &effect.stabilization_status {
                use crate::app::clip_stabilization::ClipStabilizationStatus;
                use crate::app::product_action::{ProductAction, VisualEffectProductAction};

                let text = match status {
                    ClipStabilizationStatus::Required => localizer.text("stabilization-required"),
                    ClipStabilizationStatus::Saved => localizer.text("stabilization-saved"),
                    ClipStabilizationStatus::Analyzing { completed, total } => {
                        let mut args = fluent_bundle::FluentArgs::new();
                        args.set("completed", *completed as i64);
                        args.set("total", *total as i64);
                        localizer.format("stabilization-analyzing", Some(&args))
                    }
                    ClipStabilizationStatus::Canceling => localizer.text("stabilization-canceling"),
                    ClipStabilizationStatus::Canceled => localizer.text("stabilization-canceled"),
                    ClipStabilizationStatus::Failed(detail) => {
                        localizer.format_text("stabilization-failed", "detail", detail)
                    }
                };
                let active = matches!(
                    status,
                    ClipStabilizationStatus::Analyzing { .. } | ClipStabilizationStatus::Canceling
                );
                let allowed = if active {
                    matches!(status, ClipStabilizationStatus::Analyzing { .. })
                } else {
                    can_edit && effect.can_analyze_stabilization
                };
                let action = selected_clip.filter(|_| allowed).map(|selection| {
                    let target =
                        VisualEffectTargetPayload { clip_id: selection.clip_id, effect_id };
                    let action = if active {
                        VisualEffectProductAction::CancelStabilization(target)
                    } else {
                        VisualEffectProductAction::AnalyzeStabilization(target)
                    };
                    ProductAction::VisualEffect(action).into_external_action()
                });
                let button = if active {
                    "stabilization-cancel"
                } else {
                    "stabilization-analyze"
                };
                section = section.with_row(PropertyRow::new(
                    localizer.text("stabilization-analysis"),
                    Box::new(
                        FlexContainer::row(vec![
                            FlexChild::flex(Box::new(Label::new(text).muted()), 1.0),
                            FlexChild::fixed(Box::new(
                                Button::new(localizer.text(button))
                                    .enabled(allowed)
                                    .on_click(action),
                            )),
                        ])
                        .with_gap(8.0),
                    ),
                ));
            }
            if effect.legacy_vignette {
                let action = selected_clip.filter(|_| can_edit).map(|selection| {
                    crate::app::ui_actions::visual_effect_use_controlled_vignette_action(
                        crate::app::product_action::VisualEffectTargetPayload {
                            clip_id: selection.clip_id,
                            effect_id,
                        },
                    )
                });
                section = section.with_row(PropertyRow::new(
                    localizer.text("inspector-vignette-legacy"),
                    Box::new(
                        FlexContainer::row(vec![
                            FlexChild::flex(
                                Box::new(
                                    Label::new(
                                        localizer.text("inspector-vignette-use-controlled-help"),
                                    )
                                    .muted(),
                                ),
                                1.0,
                            ),
                            FlexChild::fixed(Box::new(
                                Button::new(localizer.text("inspector-vignette-use-controlled"))
                                    .enabled(can_edit)
                                    .on_click(action),
                            )),
                        ])
                        .with_gap(8.0),
                    ),
                ));
            }

            if let Some(matrix) = effect.channel_matrix.as_ref() {
                section = section.with_row(
                    PropertyRow::full_width(Box::new(
                        crate::app_ui::channel_matrix::ChannelMatrixEditor::new(
                            localizer,
                            matrix,
                            can_edit,
                            selected_clip,
                            effect_id,
                        ),
                    ))
                    .with_content_height()
                    .with_tooltip(localizer.text("inspector-channel-matrix-help")),
                );
                let reset_action = selected_clip
                    .map(|selection| VisualEffectTargetPayload {
                        clip_id: selection.clip_id,
                        effect_id,
                    })
                    .map(crate::app::ui_actions::visual_effect_reset_channel_mixer_matrix_action);
                let mut reset =
                    Button::new(localizer.text("inspector-channel-matrix-reset-identity"))
                        .enabled(can_edit && matrix.can_reset_identity && reset_action.is_some())
                        .on_click(reset_action);
                reset.set_control_inspection_key(Some(format!(
                    "inspector-channel-matrix:{effect_id}:identity"
                )));
                section = section.with_row(
                    PropertyRow::new(
                        localizer.text("inspector-channel-matrix-actions"),
                        Box::new(reset),
                    )
                    .with_tooltip(localizer.text("inspector-channel-matrix-reset-help")),
                );
            }
            use inspector_groups::{InspectorEffectOwner, VisibleEffectRow};
            let owner = selected_clip.map(|selection| InspectorEffectOwner::Effect {
                clip_id: selection.clip_id,
                effect_id,
            });
            if let Some(groups) = &effect.groups {
                for (depth, row) in groups.visible_rows() {
                    let indent = inspector_group_indent(depth);
                    match row {
                        VisibleEffectRow::Group { group, expanded, .. } => {
                            section.push_row(inspector_group_row(
                                localizer, group, expanded, owner, indent,
                            ));
                        }
                        VisibleEffectRow::Property(index) => {
                            push_effect_property_rows(
                                &mut section,
                                localizer,
                                &effect.properties[index],
                                can_edit,
                                selected_clip,
                                effect_id,
                                indent,
                                &model.masks,
                            );
                        }
                        VisibleEffectRow::Button { index, enabled } => {
                            section.push_row(inspector_button_row(
                                &effect.buttons[index],
                                can_edit && effect.enabled && enabled,
                                owner,
                            ));
                        }
                    }
                }
            } else {
                for button in &effect.buttons {
                    section.push_row(inspector_button_row(
                        button,
                        can_edit && effect.enabled,
                        owner,
                    ));
                }
                let mut previous_group = None;
                for property in &effect.properties {
                    if property.group_name.as_deref() != previous_group {
                        if let Some(group_name) = &property.group_name {
                            section.push_row(PropertyRow::new(
                                property.group_label.as_ref().unwrap_or(group_name).clone(),
                                Box::new(Label::new("")),
                            ));
                        }
                        previous_group = property.group_name.as_deref();
                    }
                    push_effect_property_rows(
                        &mut section,
                        localizer,
                        property,
                        can_edit,
                        selected_clip,
                        effect_id,
                        0.0,
                        &model.masks,
                    );
                }
            }
            panel = panel.with_section(section);
        }
    }

    if let Some(curve) = &model.layer_curve
        && curve.keys.iter().any(|key| key.keyframe_id.is_some())
    {
        let mut section = PropertySection::new(localizer.text("inspector-animation"));
        section.push_row(PropertyRow::new(
            localizer.text("inspector-curve"),
            Box::new(layer_channel_selector(model, localizer)),
        ));
        section.push_row(
            PropertyRow::new("", Box::new(layer_editor(model, localizer, curve.clone())))
                .with_label_width(0.0)
                .with_height(current_theme().spacing.inspector_transform_row_height * 4.0),
        );
        panel.push_section(section);
    }
    panel
}

pub(super) fn layer_channel_selector(
    model: &InspectorPanelModel,
    localizer: &Localizer,
) -> Dropdown {
    let selected = model.layer_curve_channel;
    let items = LayerCurveChannel::ALL
        .into_iter()
        .map(|channel| {
            MenuItem::new(localizer.text(channel.label_id()), channel.action())
                .checked(channel == selected)
        })
        .collect();
    Dropdown::new(localizer.text(selected.label_id()), items)
}

pub(super) fn layer_editor(
    model: &InspectorPanelModel,
    localizer: &Localizer,
    curve_model: InspectorCurveModel,
) -> CurveEditor {
    let selected_clip = model.selected_clip;
    let can_edit = selected_clip.is_some() && model.is_editable;
    numeric_curve_editor(
        localizer,
        selected_clip.map(|selection| ParameterCurveGestureTarget::Clip {
            channel_index: curve_model.channel_index,
            clip_id: selection.clip_id,
            parameter: curve_model.property.clone(),
        }),
        curve_model,
        can_edit,
        None,
        move |curve, edit| inspector_curve_edit_action(selected_clip, curve, edit),
        move |curve, keyframe_ids, interpolation| {
            selected_clip.map(|selection| {
                clip_edit_numeric_curve_action(ClipEditNumericCurvePayload {
                    channel_index: curve.channel_index,
                    clip_id: selection.clip_id,
                    parameter: curve.property.clone(),
                    edit: ClipCurveEditPayload::SetInterpolations {
                        keyframe_ids: keyframe_ids.to_vec(),
                        interpolation,
                    },
                })
            })
        },
    )
}

fn inspector_group_indent(depth: usize) -> f32 {
    depth.min(6) as f32 * mondrian_ui_theme::current_theme().spacing.xs
}

fn inspector_group_row(
    localizer: &Localizer,
    group: &mondrian_effects::effect::EffectInspectorGroup,
    expanded: bool,
    owner: Option<inspector_groups::InspectorEffectOwner>,
    indent: f32,
) -> PropertyRow {
    use inspector_groups::{InspectorEffectOwner, ToggleEffectGroup};

    let action =
        owner.map(|owner| ToggleEffectGroup { owner, group_id: group.id.clone() }.action());
    let (message, icon) = if expanded {
        ("inspector-effect-group-collapse", AppIcon::CaretDown)
    } else {
        ("inspector-effect-group-expand", AppIcon::CaretRight)
    };
    let tooltip = localizer.format_text(message, "name", &group.label);
    let mut control = effect_icon_button(icon, tooltip.clone(), tooltip, action.is_some(), action);
    let key = owner.map(|owner| match owner {
        InspectorEffectOwner::Effect { clip_id, effect_id } => {
            format!("inspector.effect.{clip_id}.{effect_id}.group.{}", group.id)
        }
        InspectorEffectOwner::VideoTransition(id) => {
            format!("inspector.transition.{id}.group.{}", group.id)
        }
    });
    control.set_control_inspection_key(key);
    PropertyRow::new(group.label.clone(), control).with_label_indent(indent)
}

fn push_transition_property_rows(
    section: &mut PropertySection,
    localizer: &Localizer,
    transition: &InspectorVideoTransitionModel,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    indent: f32,
) {
    let id = transition.transition_id;
    let current_key = property
        .is_animatable
        .then(|| transition.current_keys.contains(&property.address));
    section.push_row(
        transition_parameter_row(localizer, property, can_edit, id, current_key)
            .with_label_indent(indent),
    );
    if let Some(curve) = transition_curve_row(localizer, property, can_edit, id) {
        section.push_row(curve.with_label_indent(indent));
    }
}

fn transition_parameter_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    transition_id: mondrian_core::VideoTransitionId,
    current_key: Option<bool>,
) -> PropertyRow {
    inspector_property_row(
        localizer,
        property,
        can_edit && property.is_enabled(),
        Some(InspectorPropertyTarget::VideoTransition {
            transition_id,
            parameter: property.address.clone(),
        }),
        current_key,
    )
    .with_key(transition_parameter_row_key(
        transition_id,
        property,
        "value",
    ))
}

fn transition_parameter_row_key(
    transition_id: mondrian_core::VideoTransitionId,
    property: &InspectorEffectPropertyModel,
    role: &str,
) -> String {
    format!(
        "inspector.transition.{transition_id}.{}.{role}",
        property.address.animation_track_id
    )
}

pub(crate) fn replace_inspector_transition_parameter_rows(
    widget: &mut dyn Widget,
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    transition_id: mondrian_core::VideoTransitionId,
    current_key: Option<bool>,
) {
    find_property_panel(widget, &mut |panel| {
        let key = transition_parameter_row_key(transition_id, property, "value");
        if !panel.replace_row_control(&key, || {
            transition_parameter_row(localizer, property, can_edit, transition_id, current_key)
        }) {
            return false;
        }
        if let Some(curve) = transition_curve_row(localizer, property, can_edit, transition_id) {
            let key = transition_parameter_row_key(transition_id, property, "curve");
            panel.replace_row_control(&key, || curve);
        }
        true
    });
}

fn transition_curve_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    transition_id: mondrian_core::VideoTransitionId,
) -> Option<PropertyRow> {
    let curve = property.numeric_curve.as_ref()?;
    if !curve.curve.keys.iter().any(|key| key.keyframe_id.is_some()) {
        return None;
    }
    let curve_model = curve.curve.clone();
    let can_edit = can_edit && property.is_enabled();
    Some(
        PropertyRow::new(
            localizer.format_text("inspector-effect-curve", "name", &property.label),
            Box::new(numeric_curve_editor(
                localizer,
                Some(ParameterCurveGestureTarget::VideoTransition {
                    transition_id,
                    parameter: property.address.clone(),
                }),
                curve_model,
                can_edit,
                Some(property.schema.allowed_interpolations.clone()),
                move |curve, edit| {
                    Some(
                        crate::app::ui_actions::video_transition_edit_numeric_curve_action(
                            crate::app::product_action::VideoTransitionEditNumericCurvePayload {
                                transition_id,
                                parameter: curve.property.clone(),
                                edit: numeric_curve_edit_payload(curve, edit)?,
                            },
                        ),
                    )
                },
                move |curve, ids, interpolation| {
                    Some(
                        crate::app::ui_actions::video_transition_edit_numeric_curve_action(
                            crate::app::product_action::VideoTransitionEditNumericCurvePayload {
                                transition_id,
                                parameter: curve.property.clone(),
                                edit: ClipCurveEditPayload::SetInterpolations {
                                    keyframe_ids: ids.to_vec(),
                                    interpolation,
                                },
                            },
                        ),
                    )
                },
            )),
        )
        .with_height(118.0)
        .with_key(transition_parameter_row_key(
            transition_id,
            property,
            "curve",
        )),
    )
}

fn push_effect_property_rows(
    section: &mut PropertySection,
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    indent: f32,
    masks: &[InspectorMaskModel],
) {
    section.push_row(
        effect_property_row(localizer, property, can_edit, selection, effect_id, masks)
            .with_label_indent(indent),
    );
    if let Some(curve) =
        effect_curve_property_row(localizer, property, can_edit, selection, effect_id)
    {
        section.push_row(curve.with_label_indent(indent));
    }
}

fn inspector_button_row(
    button: &mondrian_effects::effect::EffectButtonDescription,
    can_invoke: bool,
    owner: Option<inspector_groups::InspectorEffectOwner>,
) -> PropertyRow {
    use crate::app::product_action::{
        VideoTransitionPressButtonPayload, VideoTransitionProductAction,
        VisualEffectPressButtonPayload, VisualEffectProductAction,
    };
    use inspector_groups::InspectorEffectOwner;

    let action = owner.map(|owner| {
        match owner {
            InspectorEffectOwner::Effect { clip_id, effect_id } => ProductAction::VisualEffect(
                VisualEffectProductAction::PressButton(VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: button.name.clone(),
                }),
            ),
            InspectorEffectOwner::VideoTransition(transition_id) => {
                ProductAction::VideoTransition(VideoTransitionProductAction::PressButton(
                    VideoTransitionPressButtonPayload { transition_id, name: button.name.clone() },
                ))
            }
        }
        .into_external_action()
    });
    let mut control = Button::new(button.label.clone())
        .enabled(can_invoke && button.enabled && action.is_some())
        .on_click(action);
    if let Some(owner) = owner {
        let key = inspector_button_row_key(owner, &button.name);
        control.set_control_inspection_key(Some(key.clone()));
        PropertyRow::new("", Box::new(control)).with_key(key)
    } else {
        PropertyRow::new("", Box::new(control))
    }
}

fn inspector_button_row_key(owner: inspector_groups::InspectorEffectOwner, name: &str) -> String {
    use inspector_groups::InspectorEffectOwner;
    match owner {
        InspectorEffectOwner::Effect { clip_id, effect_id } => {
            format!("inspector.effect.{clip_id}.{effect_id}.button.{name}")
        }
        InspectorEffectOwner::VideoTransition(id) => {
            format!("inspector.transition.{id}.button.{name}")
        }
    }
}

pub(in crate::app_ui) fn replace_inspector_button_row(
    widget: &mut dyn Widget,
    button: &mondrian_effects::effect::EffectButtonDescription,
    enabled: bool,
    owner: inspector_groups::InspectorEffectOwner,
) -> bool {
    let key = inspector_button_row_key(owner, &button.name);
    find_property_panel(widget, &mut |panel| {
        panel.replace_row_control(&key, || inspector_button_row(button, enabled, Some(owner)))
    })
}

fn find_property_panel(
    widget: &mut dyn Widget,
    update: &mut impl FnMut(&mut PropertyPanel) -> bool,
) -> bool {
    if let Some(panel) = widget.as_any_mut().and_then(|any| any.downcast_mut::<PropertyPanel>())
        && update(panel)
    {
        return true;
    }
    (0..widget.child_count()).any(|index| {
        widget.child_mut(index).is_some_and(|child| find_property_panel(child, update))
    })
}

pub(super) fn inspector_blend_mode_dropdown(
    model: &InspectorBlendModeModel,
    clip_id: ClipId,
    can_edit: bool,
) -> Dropdown {
    let mut items = Vec::with_capacity(model.options.len() + 6);
    for option in &model.options {
        if option.separator_before {
            items.push(MenuItem::separator());
        }
        let action = (option.mode != model.selected).then(|| {
            crate::app::ui_actions::clip_set_blend_mode_action(
                crate::app::ui_actions::ClipSetBlendModePayload {
                    clip_id,
                    blend_mode: option.mode,
                },
            )
        });
        items.push(
            MenuItem::new(option.label.clone(), action).checked(option.mode == model.selected),
        );
    }
    Dropdown::new(model.selected_label.clone(), items)
        .with_max_visible_items(14)
        .enabled(can_edit)
}

pub(super) fn numeric_slider_input_control<T: mondrian_ui_widgets::NumberInputValue, R>(
    value: T,
    min: T,
    max: T,
    step: Option<T>,
    decimals: usize,
    enabled: bool,
    action: impl Fn(T) -> R + 'static,
) -> Box<dyn Widget>
where
    R: Into<Option<Action>>,
{
    numeric_slider_input_control_with_hard_range(
        value, min, max, min, max, step, decimals, enabled, action,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn numeric_slider_input_control_with_hard_range<
    T: mondrian_ui_widgets::NumberInputValue,
    R,
>(
    value: T,
    soft_min: T,
    soft_max: T,
    hard_min: T,
    hard_max: T,
    step: Option<T>,
    decimals: usize,
    enabled: bool,
    action: impl Fn(T) -> R + 'static,
) -> Box<dyn Widget>
where
    R: Into<Option<Action>>,
{
    Box::new(numeric_slider_pair(
        value, soft_min, soft_max, hard_min, hard_max, step, decimals, enabled, action,
    ))
}

#[allow(clippy::too_many_arguments)]
fn numeric_slider_pair<T: mondrian_ui_widgets::NumberInputValue, R>(
    value: T,
    soft_min: T,
    soft_max: T,
    hard_min: T,
    hard_max: T,
    step: Option<T>,
    decimals: usize,
    enabled: bool,
    action: impl Fn(T) -> R + 'static,
) -> NumericSliderInputControl<T>
where
    R: Into<Option<Action>>,
{
    let action: Rc<dyn Fn(T) -> Option<Action>> = Rc::new(move |value| action(value).into());
    let presented_value = Rc::new(std::cell::Cell::new(value));
    let mut slider = Slider::new(value.ratio(soft_min, soft_max), 0.0, 1.0)
        .enabled(enabled && soft_min != soft_max);
    let step = step.filter(|step| step.is_positive());
    if let Some(step) = step {
        let ratio_step = soft_min.offset(step, true).ratio(soft_min, soft_max);
        if ratio_step > 0.0 {
            slider = slider.with_step(ratio_step);
        }
    }
    let author_adapter = parameter_value_edit_adapter(Rc::clone(&action));
    let slider_value = Rc::clone(&presented_value);
    let drag_origin = std::cell::Cell::new(None);
    slider = slider.on_edit(move |phase, ratio| {
        use mondrian_ui_widgets::ValueEdit;
        match phase {
            ValueEdit::Begin(_) => {
                drag_origin.set(Some(slider_value.get()));
                slider_value.set(T::from_ratio(ratio, soft_min, soft_max, step));
            }
            ValueEdit::Single | ValueEdit::Update(_) => {
                slider_value.set(T::from_ratio(ratio, soft_min, soft_max, step));
            }
            ValueEdit::Finish(_) => drag_origin.set(None),
            ValueEdit::Cancel(_) => {
                if let Some(origin) = drag_origin.take() {
                    slider_value.set(origin);
                }
            }
        }
        author_adapter(phase, slider_value.get())
    });

    let mut input = NumberInput::new(value, hard_min, hard_max)
        .with_width(72.0)
        .with_decimals(decimals)
        .enabled(enabled);
    if let Some(step) = step {
        input = input.with_step(step);
    }
    // The admitted model, rather than formatted text, owns the numeric
    // baseline and hard range used by this current presentation pair.
    presented_value.set(input.committed_value());
    let (entry_min, entry_max) = input.range();
    let semantic_value = Rc::clone(&presented_value);
    slider = slider.with_accessible_value(move || {
        semantic_value.get().accessibility_value(entry_min, entry_max)
    });
    let input_action = Rc::clone(&action);
    let input_value = Rc::clone(&presented_value);
    input = input.on_change(move |value| {
        input_value.set(value);
        input_action(value)
    });

    NumericSliderInputControl {
        id: mondrian_ui_core::WidgetId::new(),
        slider,
        input,
        presented_value,
        soft_min,
        soft_max,
        layout: mondrian_ui_layout::FlexLayout {
            gap: current_theme().spacing.sm,
            align_items: mondrian_ui_layout::AlignItems::Center,
            ..mondrian_ui_layout::FlexLayout::row()
        },
        bounds: mondrian_ui_core::Rect::ZERO,
    }
}

/// Translate the shared widget ValueEdit phases into the existing App author gesture.
fn parameter_value_edit_adapter<T: 'static>(
    action: Rc<dyn Fn(T) -> Option<Action>>,
) -> impl Fn(mondrian_ui_widgets::ValueEdit, T) -> Option<Action> {
    let author_interaction = std::cell::Cell::new(false);
    move |phase, value| {
        use mondrian_ui_widgets::ValueEdit;
        if author_interaction.get() {
            let boundary = match phase {
                ValueEdit::Finish(gesture_id) => {
                    Some(ParameterGestureAction::Finish { gesture_id })
                }
                ValueEdit::Cancel(gesture_id) => {
                    Some(ParameterGestureAction::Cancel { gesture_id })
                }
                _ => None,
            };
            if let Some(boundary) = boundary {
                author_interaction.set(false);
                return Some(boundary.action());
            }
        }
        let action = action(value);
        let Some(edit) = action.as_ref().and_then(ParameterGestureEdit::from_action) else {
            return if matches!(phase, ValueEdit::Finish(_)) {
                None
            } else {
                action
            };
        };
        match phase {
            ValueEdit::Single => action,
            ValueEdit::Begin(gesture_id) => {
                author_interaction.set(true);
                Some(ParameterGestureAction::Begin { gesture_id, edit }.action())
            }
            ValueEdit::Update(gesture_id) => {
                Some(ParameterGestureAction::Update { gesture_id, edit }.action())
            }
            ValueEdit::Finish(gesture_id) => {
                Some(ParameterGestureAction::Finish { gesture_id }.action())
            }
            ValueEdit::Cancel(gesture_id) => {
                Some(ParameterGestureAction::Cancel { gesture_id }.action())
            }
        }
    }
}

// The scalar here is the latest UI intent, not proof that an author command
// succeeded. The Host still validates the fresh typed owner/session, then
// rebuilds from the canonical model on refusal. No presentation/draft callback
// or pointer state is carried across that fresh projection boundary.
struct NumericSliderInputControl<T: mondrian_ui_widgets::NumberInputValue> {
    id: mondrian_ui_core::WidgetId,
    slider: Slider,
    input: NumberInput<T>,
    presented_value: Rc<std::cell::Cell<T>>,
    soft_min: T,
    soft_max: T,
    layout: mondrian_ui_layout::FlexLayout,
    bounds: mondrian_ui_core::Rect,
}

impl<T: mondrian_ui_widgets::NumberInputValue> NumericSliderInputControl<T> {
    fn adjust_slider_keyboard(
        &mut self,
        event: &mondrian_ui_core::UiEvent,
        ctx: &mut mondrian_ui_core::widget::EventContext,
    ) -> mondrian_ui_core::EventResult {
        if !self.slider.is_enabled() || ctx.focus.focused_widget() != Some(self.slider.id()) {
            return mondrian_ui_core::EventResult::Ignored;
        }
        let mondrian_ui_core::UiEvent::KeyDown { key, modifiers } = event else {
            return mondrian_ui_core::EventResult::Ignored;
        };
        let Some(adjustment) =
            mondrian_ui_widgets::NumericInputAdjustment::from_key(*key, *modifiers)
        else {
            return mondrian_ui_core::EventResult::Ignored;
        };
        // Finish the pointer gesture before the fresh discrete scalar command.
        // The actual entry model, not the Slider ratio, owns this next value.
        self.slider.finish_pointer_edit(ctx);
        let result = self.input.adjust_unfocused_from_keyboard(adjustment, ctx);
        if result == mondrian_ui_core::EventResult::Handled && self.synchronize_peers() {
            ctx.request_repaint();
        }
        result
    }

    fn synchronize_peers(&mut self) -> bool {
        let value = self.presented_value.get();
        let slider_changed = self.slider.set_value(value.ratio(self.soft_min, self.soft_max));
        let input_changed = self.input.set_unfocused_value(value);
        slider_changed || input_changed
    }
}

impl<T: mondrian_ui_widgets::NumberInputValue> Widget for NumericSliderInputControl<T> {
    fn id(&self) -> mondrian_ui_core::WidgetId {
        self.id
    }

    fn measure(&self, constraint: mondrian_ui_core::LayoutConstraint) -> mondrian_ui_core::Size {
        self.layout
            .measure_with_flex(constraint, &[&self.slider, &self.input], &[1.0, 0.0])
    }

    fn layout(&mut self, bounds: mondrian_ui_core::Rect) {
        self.bounds = bounds;
        self.synchronize_peers();
        let rects =
            self.layout.compute_with_flex(bounds, &[&self.slider, &self.input], &[1.0, 0.0]);
        self.slider.layout(rects[0]);
        self.input.layout(rects[1]);
    }

    fn event(
        &mut self,
        event: &mondrian_ui_core::UiEvent,
        ctx: &mut mondrian_ui_core::widget::EventContext,
    ) -> mondrian_ui_core::EventResult {
        if self.adjust_slider_keyboard(event, ctx) == mondrian_ui_core::EventResult::Handled {
            return mondrian_ui_core::EventResult::Handled;
        }
        let result = if self.input.event(event, ctx) == mondrian_ui_core::EventResult::Handled {
            mondrian_ui_core::EventResult::Handled
        } else {
            self.slider.event(event, ctx)
        };
        if result == mondrian_ui_core::EventResult::Handled {
            self.after_child_event(event, ctx);
        }
        result
    }

    fn before_child_event(
        &mut self,
        event: &mondrian_ui_core::UiEvent,
        ctx: &mut mondrian_ui_core::widget::EventContext,
    ) -> mondrian_ui_core::EventResult {
        self.adjust_slider_keyboard(event, ctx)
    }

    fn after_child_event(
        &mut self,
        _event: &mondrian_ui_core::UiEvent,
        ctx: &mut mondrian_ui_core::widget::EventContext,
    ) -> mondrian_ui_core::EventResult {
        if self.synchronize_peers() {
            ctx.request_repaint();
        }
        mondrian_ui_core::EventResult::Ignored
    }

    fn commit_pending_input(&mut self, ctx: &mut mondrian_ui_core::widget::EventContext) -> bool {
        let changed = self.input.commit_pending_input(ctx);
        if self.synchronize_peers() {
            ctx.request_repaint();
        }
        changed
    }

    fn paint(&self, ctx: &mut mondrian_ui_core::widget::PaintContext) {
        self.slider.paint(ctx);
        self.input.paint(ctx);
    }

    fn hit_test(&self, point: mondrian_ui_core::Point) -> bool {
        self.bounds.contains(point) || self.slider.hit_test(point) || self.input.hit_test(point)
    }

    fn child_count(&self) -> usize {
        2
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.slider),
            1 => Some(&self.input),
            _ => None,
        }
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.slider),
            1 => Some(&mut self.input),
            _ => None,
        }
    }
}

pub(super) fn inspector_bool_action(
    selection: Option<SelectedClipRef>,
    value: bool,
) -> Option<Action> {
    selection.map(|selection| {
        clip_set_enabled_action(ClipSetEnabledPayload {
            clip_id: selection.clip_id,
            enabled: value,
        })
    })
}

pub(super) fn inspector_audio_source_action(
    selection: Option<SelectedClipRef>,
    edit_id: AudioComponentEditId,
    source: AudioComponentSource,
) -> Option<Action> {
    audio_component_mutation_action(
        selection,
        edit_id,
        AudioComponentMutation::SetSource { value: source },
    )
}

/// Map percent edits back to canonical pan, retaining the exact focus baseline.
pub(super) fn inspector_audio_pan_action(
    selection: Option<SelectedClipRef>,
    edit_id: AudioComponentEditId,
    original: f64,
    percent: f64,
) -> Option<Action> {
    let value = if percent == original * 100.0 {
        original
    } else {
        percent / 100.0
    };
    audio_component_mutation_action(selection, edit_id, AudioComponentMutation::SetPan { value })
}

const INSPECTOR_AUDIO_FADE_TIMESCALE: u32 = 1_000;

pub(super) fn inspector_audio_fade_duration_action(
    selection: Option<SelectedClipRef>,
    edit_id: AudioComponentEditId,
    fade_in: bool,
    seconds: f64,
    original: Option<AudioFade>,
) -> Option<Action> {
    if !seconds.is_finite() {
        return None;
    }
    let baseline = original.map(|fade| fade.duration.to_f64()).unwrap_or(0.0);
    let curve = original.map(|fade| fade.curve).unwrap_or(AudioFadeCurve::EqualPower);
    let fade = if seconds == baseline {
        original
    } else if seconds <= 0.0 {
        None
    } else {
        let Ok(duration) =
            TimelineTime::from_f64_quantized(seconds, INSPECTOR_AUDIO_FADE_TIMESCALE)
        else {
            return None;
        };
        (duration > TimelineTime::ZERO).then_some(AudioFade { duration, curve })
    };
    let mutation = if fade_in {
        AudioComponentMutation::SetFadeIn { value: fade }
    } else {
        AudioComponentMutation::SetFadeOut { value: fade }
    };
    audio_component_mutation_action(selection, edit_id, mutation)
}

pub(super) fn audio_fade_curve_items(
    selection: Option<SelectedClipRef>,
    edit_id: AudioComponentEditId,
    fade_in: bool,
    fade: Option<AudioFade>,
    localizer: &Localizer,
) -> Vec<MenuItem> {
    let Some(fade) = fade else {
        return Vec::new();
    };
    [AudioFadeCurve::ConstantGain, AudioFadeCurve::EqualPower]
        .into_iter()
        .map(|curve| {
            let updated = Some(AudioFade { duration: fade.duration, curve });
            let mutation = if fade_in {
                AudioComponentMutation::SetFadeIn { value: updated }
            } else {
                AudioComponentMutation::SetFadeOut { value: updated }
            };
            MenuItem::new(
                audio_fade_curve_label(curve, localizer),
                audio_component_mutation_action(selection, edit_id, mutation),
            )
            .checked(curve == fade.curve)
        })
        .collect()
}

pub(super) fn audio_fade_curve_label(curve: AudioFadeCurve, localizer: &Localizer) -> String {
    localizer.text(match curve {
        AudioFadeCurve::ConstantGain => "inspector-audio-fade-constant-gain",
        AudioFadeCurve::EqualPower => "inspector-audio-fade-equal-power",
    })
}

pub(super) fn inspector_audio_rebind_action(
    asset_id: AssetId,
    component_id: AudioSourceComponentId,
    stream_index: u32,
) -> Action {
    assets_rebind_audio_component_action(AssetsRebindAudioComponentPayload {
        asset_id,
        component_id,
        stream_index,
    })
}

pub(super) fn inspector_audio_refresh_action(asset_id: AssetId) -> Action {
    assets_refresh_audio_components_action(AssetsRefreshAudioComponentsPayload { asset_id })
}

pub(super) fn inspector_color_action(
    selection: Option<SelectedClipRef>,
    color: Color,
) -> Option<Action> {
    selection.map(|selection| {
        clip_set_solid_color_action(ClipSetSolidColorPayload { clip_id: selection.clip_id, color })
    })
}

pub(super) fn inspector_parameter_action(
    selection: Option<SelectedClipRef>,
    parameter: Option<AnimationParameterAddress>,
    value: PropertyValue,
) -> Option<Action> {
    let selection = selection?;
    let parameter = parameter?;
    Some(clip_write_parameter_values_action(
        ClipWriteParameterValuesPayload {
            clip_id: selection.clip_id,
            writes: vec![ParameterValueWrite::Value { parameter, value }],
        },
    ))
}

pub(super) fn inspector_parameter_channel_action(
    selection: Option<SelectedClipRef>,
    parameter: Option<AnimationParameterAddress>,
    index: usize,
    value: f64,
) -> Option<Action> {
    let selection = selection?;
    let parameter = parameter?;
    Some(clip_write_parameter_values_action(
        ClipWriteParameterValuesPayload {
            clip_id: selection.clip_id,
            writes: vec![ParameterValueWrite::Channels {
                parameter,
                channel_values: vec![(index, value)],
            }],
        },
    ))
}

pub(super) fn inspector_timing_action(
    selection: Option<SelectedClipRef>,
    edge: TimelineTrimPayloadEdge,
    frame: f32,
    time_base: Rational,
) -> Option<Action> {
    let frame = if frame.is_finite() {
        frame.round() as i64
    } else {
        0
    };
    if let Some(selection) = selection {
        return Some(timeline_trim_clips_action(TimelineTrimClipsPayload {
            clip_ids: vec![selection.clip_id],
            edge,
            position: FramePosition::new(frame.max(0), time_base),
        }));
    }
    None
}

pub(super) fn inspector_effect_enabled_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    enabled: bool,
) -> Option<Action> {
    selection.map(|selection| {
        visual_effect_set_enabled_action(VisualEffectSetEnabledPayload {
            clip_id: selection.clip_id,
            effect_id,
            enabled,
        })
    })
}

pub(super) fn inspector_effect_select_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_effect_select_action(VisualEffectTargetPayload {
            clip_id: selection.clip_id,
            effect_id,
        })
    })
}

pub(super) fn inspector_remove_effect_row_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_effect_remove_action(VisualEffectTargetPayload {
            clip_id: selection.clip_id,
            effect_id,
        })
    })
}

pub(super) fn inspector_reorder_effect_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    placement: EffectRelativePlacement,
) -> Option<Action> {
    selection.map(|selection| {
        visual_effect_reorder_action(VisualEffectReorderPayload {
            clip_id: selection.clip_id,
            effect_id,
            placement,
        })
    })
}

pub(super) fn inspector_add_mask_action(
    selection: Option<SelectedClipRef>,
    shape: MaskShape,
) -> Option<Action> {
    selection.filter(|selection| selection.is_video_track).map(|selection| {
        visual_mask_add_to_clip_action(VisualMaskAddToClipPayload {
            clip_id: selection.clip_id,
            shape,
        })
    })
}

pub(super) fn default_bezier_power_window() -> MaskShape {
    const HANDLE: f32 = 0.193_299_9;
    MaskShape::Path {
        points: vec![
            BezierPoint {
                position: glam::Vec2::new(0.5, 0.15),
                control_in: glam::Vec2::new(-HANDLE, 0.0),
                control_out: glam::Vec2::new(HANDLE, 0.0),
            },
            BezierPoint {
                position: glam::Vec2::new(0.85, 0.5),
                control_in: glam::Vec2::new(0.0, -HANDLE),
                control_out: glam::Vec2::new(0.0, HANDLE),
            },
            BezierPoint {
                position: glam::Vec2::new(0.5, 0.85),
                control_in: glam::Vec2::new(HANDLE, 0.0),
                control_out: glam::Vec2::new(-HANDLE, 0.0),
            },
            BezierPoint {
                position: glam::Vec2::new(0.15, 0.5),
                control_in: glam::Vec2::new(0.0, HANDLE),
                control_out: glam::Vec2::new(0.0, -HANDLE),
            },
        ],
        closed: true,
    }
}

pub(super) fn inspector_mask_select_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_select_action(VisualMaskTargetPayload { clip_id: selection.clip_id, mask_id })
    })
}

pub(super) fn inspector_mask_enabled_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    enabled: bool,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_set_enabled_action(VisualMaskSetEnabledPayload {
            clip_id: selection.clip_id,
            mask_id,
            enabled,
        })
    })
}

fn with_mask_editor_controls(
    mut section: PropertySection,
    shape: InspectorMaskShapeKind,
    target: MaskEditorTarget,
    settings: MaskEditorSettings,
    localizer: &Localizer,
) -> PropertySection {
    let action =
        move |setting| MaskEditorAction::action(target, MaskEditorEdit::Presentation(setting));
    if shape == InspectorMaskShapeKind::Path {
        let modes = AnchorSelection::ALL
            .into_iter()
            .map(|mode| {
                let selected = settings.selection == mode;
                MenuItem::new(
                    localizer.text(mode.message_id()),
                    (!selected).then(|| action(MaskEditorSetting::Selection(mode))),
                )
                .checked(selected)
            })
            .collect();
        section = section
            .with_row(PropertyRow::new(
                localizer.text("mask-editor-anchor-selection"),
                Box::new(Dropdown::new(
                    localizer.text(settings.selection.message_id()),
                    modes,
                )),
            ))
            .with_row(PropertyRow::new(
                localizer.text("mask-editor-viewer"),
                Box::new(Label::new(localizer.text("mask-editor-shift-drag-hint")).muted()),
            ))
            .with_row(PropertyRow::new(
                "",
                Box::new(Label::new(localizer.text("mask-insert-point-hint")).muted()),
            ));
    }

    let colors = OverlayColor::ALL
        .into_iter()
        .map(|color| {
            let selected = settings.color == color;
            MenuItem::new(
                localizer.text(color.message_id()),
                (!selected).then(|| action(MaskEditorSetting::Color(color))),
            )
            .checked(selected)
        })
        .collect();
    section
        .with_row(PropertyRow::new(
            localizer.text("mask-editor-overlay-color"),
            Box::new(Dropdown::new(
                localizer.text(settings.color.message_id()),
                colors,
            )),
        ))
        .with_row(PropertyRow::new(
            localizer.text("mask-editor-fill-opacity"),
            Box::new(
                NumberInput::new(i64::from(settings.fill_opacity), 0, 100)
                    .with_step(1)
                    .on_change(move |value| action(MaskEditorSetting::FillOpacity(value as u8))),
            ),
        ))
        .with_row(PropertyRow::new(
            localizer.text("mask-editor-overlay-outline"),
            Box::new(
                Checkbox::new(localizer.text("mask-editor-show-outline"), settings.outline)
                    .on_change(move |outline| action(MaskEditorSetting::Outline(outline))),
            ),
        ))
}

pub(super) fn mask_participation_control(
    localizer: &Localizer,
    mask: &InspectorMaskModel,
    selection: Option<SelectedClipRef>,
    can_edit: bool,
) -> Dropdown {
    let message_id = |participation| match participation {
        MaskParticipation::ClipCoverage => "mask-participation-clip-coverage",
        MaskParticipation::EffectOnly => "mask-participation-effect-only",
    };
    let items = [
        MaskParticipation::ClipCoverage,
        MaskParticipation::EffectOnly,
    ]
    .into_iter()
    .map(|participation| {
        let selected = participation == mask.participation;
        let action = selection.filter(|_| !selected).map(|selection| {
            visual_mask_set_participation_action(VisualMaskSetParticipationPayload {
                clip_id: selection.clip_id,
                mask_id: mask.mask_id,
                participation,
            })
        });
        MenuItem::new(localizer.text(message_id(participation)), action).checked(selected)
    })
    .collect();
    Dropdown::new(localizer.text(message_id(mask.participation)), items)
        .enabled(can_edit && selection.is_some())
}

pub(super) fn inspector_mask_locked_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    locked: bool,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_set_locked_action(VisualMaskSetLockedPayload {
            clip_id: selection.clip_id,
            mask_id,
            locked,
        })
    })
}

pub(super) fn inspector_mask_shape_animation_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    enabled: bool,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_set_shape_animation_enabled_action(VisualMaskSetShapeAnimationEnabledPayload {
            clip_id: selection.clip_id,
            mask_id,
            enabled,
        })
    })
}

pub(super) fn inspector_mask_shape_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    shape: MaskShape,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_write_shape_action(VisualMaskWriteShapePayload {
            clip_id: selection.clip_id,
            mask_id,
            shape,
            interpolation: MaskShapeInterpolation::Hold,
        })
    })
}

pub(super) fn inspector_mask_start_tracking_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    model: MaskTrackingModel,
    direction: MaskTrackingDirection,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_start_tracking_action(VisualMaskStartTrackingPayload {
            clip_id: selection.clip_id,
            mask_id,
            model,
            direction,
            settings: MaskTrackingSettings::default(),
        })
    })
}

pub(super) fn inspector_mask_cancel_tracking_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_cancel_tracking_action(VisualMaskTargetPayload {
            clip_id: selection.clip_id,
            mask_id,
        })
    })
}

pub(super) fn inspector_mask_recompute_tracking_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_recompute_tracking_action(VisualMaskTargetPayload {
            clip_id: selection.clip_id,
            mask_id,
        })
    })
}

pub(super) fn inspector_tracking_status_label(
    mask: &InspectorMaskModel,
    localizer: &Localizer,
) -> String {
    let Some(status) = &mask.tracking_status else {
        return if mask.has_tracking_recipe {
            localizer.text("mask-status-generated")
        } else {
            localizer.text("mask-status-untracked")
        };
    };
    use crate::app::visual_tracking::VisualTrackingPhase;
    match status.phase {
        VisualTrackingPhase::Queued => localizer.text("mask-status-queued"),
        VisualTrackingPhase::Analyzing => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("completed", status.completed_pairs as i64);
            args.set("total", status.total_pairs as i64);
            localizer.format("mask-status-analyzing", Some(&args))
        }
        VisualTrackingPhase::Canceling => localizer.text("mask-status-canceling"),
        VisualTrackingPhase::Canceled => localizer.text("mask-status-canceled"),
        VisualTrackingPhase::Completed => localizer.text("mask-status-completed"),
        VisualTrackingPhase::CacheHit => localizer.text("mask-status-cache-hit"),
        VisualTrackingPhase::Stale => status.detail.as_deref().map_or_else(
            || localizer.text("mask-status-stale"),
            |detail| localizer.format_text("mask-status-stale-detail", "detail", detail),
        ),
        VisualTrackingPhase::Failed => status.detail.as_deref().map_or_else(
            || localizer.text("mask-status-failed"),
            |detail| localizer.format_text("mask-status-failed-detail", "detail", detail),
        ),
    }
}

pub(super) fn inspector_remove_mask_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_remove_action(VisualMaskTargetPayload { clip_id: selection.clip_id, mask_id })
    })
}

pub(super) fn inspector_reorder_mask_action(
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
    placement: MaskRelativePlacement,
) -> Option<Action> {
    selection.map(|selection| {
        visual_mask_reorder_action(VisualMaskReorderPayload {
            clip_id: selection.clip_id,
            mask_id,
            placement,
        })
    })
}

fn numeric_tangents(
    model: &InspectorCurveModel,
    property: &mondrian_core::AnimatedProperty,
) -> Vec<CurveTangent> {
    let end = match model.visible_range.end() {
        Ok(end) => end,
        Err(_) => return Vec::new(),
    };
    property
        .channel_keyframe_controls(model.channel_index)
        .filter(|control| control.key_time >= model.visible_range.start && control.key_time <= end)
        .filter_map(|control| {
            crate::app_ui::curve_tangents::project(
                control.keyframe_id,
                control.side,
                (control.key_time, control.key_value),
                control.neighbor_time,
                control.handle,
                model.visible_range,
            )
        })
        .collect()
}

pub(super) fn node_graph_node_action(
    selection: Option<SelectedClipRef>,
    targets: &[NodeGraphNodeTarget],
    node_id: &str,
) -> Option<Action> {
    let selection = selection?;
    match targets
        .iter()
        .find_map(|entry| (entry.node_id == node_id).then_some(entry.target))
    {
        Some(NodeGraphTarget::Effect(effect_id)) => {
            Some(visual_effect_select_action(VisualEffectTargetPayload {
                clip_id: selection.clip_id,
                effect_id,
            }))
        }
        Some(NodeGraphTarget::Clip | NodeGraphTarget::Output) => {
            node_graph_clip_action(Some(selection))
        }
        None => None,
    }
}

pub(super) fn node_graph_clip_action(selection: Option<SelectedClipRef>) -> Option<Action> {
    selection.map(|selection| {
        timeline_select_clip_action(TimelineSelectClipPayload {
            clip_id: selection.clip_id,
            mode: TimelineClipSelectionModePayload::Replace,
        })
    })
}

pub(super) fn effect_property_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    masks: &[InspectorMaskModel],
) -> PropertyRow {
    let row = inspector_property_row_with_masks(
        localizer,
        property,
        can_edit && property.is_enabled(),
        selection.map(|selection| InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: property.address.clone(),
        }),
        property.numeric_curve.as_ref().map(|curve| curve.current_keyframe_id.is_some()),
        masks,
    );
    if let Some(selection) = selection {
        row.with_key(effect_parameter_row_key(
            selection.clip_id,
            effect_id,
            property,
            "value",
        ))
    } else {
        row
    }
}

fn effect_parameter_row_key(
    clip: ClipId,
    effect: EffectId,
    property: &InspectorEffectPropertyModel,
    role: &str,
) -> String {
    format!(
        "inspector.effect.{clip}.{effect}.{}.{role}",
        property.address.animation_track_id
    )
}

pub(crate) fn replace_inspector_effect_parameter_rows(
    widget: &mut dyn Widget,
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: SelectedClipRef,
    effect: EffectId,
    masks: &[InspectorMaskModel],
) -> bool {
    find_property_panel(widget, &mut |panel| {
        let key = effect_parameter_row_key(selection.clip_id, effect, property, "value");
        if panel.replace_row_control(&key, || {
            effect_property_row(
                localizer,
                property,
                can_edit,
                Some(selection),
                effect,
                masks,
            )
        }) {
            if let Some(curve) =
                effect_curve_property_row(localizer, property, can_edit, Some(selection), effect)
            {
                let key = effect_parameter_row_key(selection.clip_id, effect, property, "curve");
                panel.replace_row_control(&key, || curve);
            }
            return true;
        }
        false
    })
}

fn effect_curve_property_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selected_clip: Option<SelectedClipRef>,
    effect_id: EffectId,
) -> Option<PropertyRow> {
    let curve = property.numeric_curve.as_ref()?;
    if !curve.curve.keys.iter().any(|key| key.keyframe_id.is_some()) {
        return None;
    }
    let can_edit = can_edit && property.is_enabled();
    let curve_model = curve.curve.clone();
    let mut row = PropertyRow::new(
        localizer.format_text("inspector-effect-curve", "name", &property.label),
        Box::new(numeric_curve_editor(
            localizer,
            selected_clip.map(|selection| ParameterCurveGestureTarget::Effect {
                clip_id: selection.clip_id,
                effect_id,
                parameter: curve_model.property.clone(),
            }),
            curve_model,
            can_edit,
            Some(property.schema.allowed_interpolations.clone()),
            move |curve, edit| effect_curve_edit_action(selected_clip, effect_id, curve, edit),
            move |curve, keyframe_ids, interpolation| {
                selected_clip.map(|selection| {
                    visual_effect_edit_numeric_curve_action(VisualEffectEditNumericCurvePayload {
                        clip_id: selection.clip_id,
                        effect_id,
                        parameter: curve.property.clone(),
                        edit: ClipCurveEditPayload::SetInterpolations {
                            keyframe_ids: keyframe_ids.to_vec(),
                            interpolation,
                        },
                    })
                })
            },
        )),
    )
    .with_height(118.0);
    if let Some(selection) = selected_clip {
        row = row.with_key(effect_parameter_row_key(
            selection.clip_id,
            effect_id,
            property,
            "curve",
        ));
    }
    Some(row)
}

pub(super) fn mask_property_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: Option<SelectedClipRef>,
    mask_id: MaskId,
) -> PropertyRow {
    inspector_property_row(
        localizer,
        property,
        can_edit,
        selection.map(|selection| InspectorPropertyTarget::Mask {
            clip_id: selection.clip_id,
            mask_id,
            parameter: property.address.clone(),
        }),
        None,
    )
}

pub(super) fn clip_property_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: Option<SelectedClipRef>,
) -> PropertyRow {
    inspector_property_row(
        localizer,
        property,
        can_edit,
        selection.map(|selection| InspectorPropertyTarget::Clip {
            clip_id: selection.clip_id,
            parameter: property.address.clone(),
        }),
        None,
    )
}

fn inspector_toggle_key_action(target: &InspectorPropertyTarget) -> Option<Action> {
    match target {
        InspectorPropertyTarget::Effect { clip_id, effect_id, parameter } => Some(
            visual_effect_toggle_current_key_action(VisualEffectParameterTargetPayload {
                clip_id: *clip_id,
                effect_id: *effect_id,
                parameter: parameter.clone(),
            }),
        ),
        InspectorPropertyTarget::VideoTransition { transition_id, parameter } => Some(
            crate::app::ui_actions::video_transition_toggle_current_key_action(
                crate::app::ui_actions::VideoTransitionParameterTargetPayload {
                    transition_id: *transition_id,
                    parameter: parameter.clone(),
                },
            ),
        ),
        InspectorPropertyTarget::Clip { clip_id, parameter } => Some(
            ProductAction::Clip(
                crate::app::product_action::ClipProductAction::ToggleCurrentKey(
                    crate::app::product_action::ClipParameterTargetPayload {
                        clip_id: *clip_id,
                        parameter: parameter.clone(),
                    },
                ),
            )
            .into_external_action(),
        ),
        InspectorPropertyTarget::Mask { .. } => None,
    }
}

#[cfg(test)]
mod temporal_handle_tests;

#[cfg(test)]
mod displayed_native_parameter_control_contracts;

#[cfg(test)]
mod explicit_native_parameter_query_controls;
