//! Basic Title Inspector composition. The title definition still owns its
//! values/ranges, identities, animation and persistence.
use super::*;
use crate::app::preview_title_task::TitleFontCatalogState;
use mondrian_core::BasicTitle;
use mondrian_ui_core::LayoutConstraint;
use mondrian_ui_layout::AlignItems;
use mondrian_ui_widgets::{
    ColorPickerTrigger, IconButton, SegmentedButtonGroup, SegmentedButtonItem,
};

const TYPOGRAPHY: &str = "inspector-basic-title";

fn section_heading(path: &str) -> &'static str {
    use mondrian_core::TITLE_METADATA_LINE_PATHS;
    const METADATA_HEADINGS: [&str; TITLE_METADATA_LINE_PATHS.len()] = [
        "inspector-title-metadata-line-1",
        "inspector-title-metadata-line-2",
        "inspector-title-metadata-line-3",
        "inspector-title-metadata-line-4",
        "inspector-title-metadata-line-5",
    ];
    match path {
        BasicTitle::STROKE_WIDTH_PATH | BasicTitle::STROKE_COLOR_PATH => "inspector-title-outline",
        BasicTitle::SHADOW_DISTANCE_PATH
        | BasicTitle::SHADOW_ANGLE_PATH
        | BasicTitle::SHADOW_SOFTNESS_PATH
        | BasicTitle::SHADOW_COLOR_PATH => "inspector-title-shadow",
        BasicTitle::BACKGROUND_COLOR_PATH | BasicTitle::BACKGROUND_OPACITY_PATH => {
            "inspector-title-background"
        }
        BasicTitle::OPACITY_PATH => "inspector-title-compositing",
        path if BasicTitle::TIMECODE_PROPERTY_PATHS.contains(&path) => "inspector-title-timecode",
        path if BasicTitle::NUMBERS_PROPERTY_PATHS.contains(&path) => "inspector-title-numbers",
        path if BasicTitle::CLIP_INFO_PROPERTY_PATHS.contains(&path) => "inspector-title-clip-info",
        _ => TITLE_METADATA_LINE_PATHS
            .into_iter()
            .zip(METADATA_HEADINGS)
            .find_map(|(line, heading)| line.contains(path).then_some(heading))
            .unwrap_or(TYPOGRAPHY),
    }
}

/// Keep the model's visibility and definition order. Paired typography rows
/// stay compact while repeated line controls get distinct localized headings.
pub(super) fn push_title_sections(
    panel: &mut PropertyPanel,
    model: &InspectorPanelModel,
    localizer: &Localizer,
    can_edit: bool,
) {
    for properties in model
        .clip_properties
        .chunk_by(|a, b| section_heading(&a.path) == section_heading(&b.path))
    {
        let heading = section_heading(&properties[0].path);
        let mut section = PropertySection::new(localizer.text(heading));
        if heading == TYPOGRAPHY {
            push_typography_rows(&mut section, properties, model, localizer, can_edit);
        } else {
            for property in properties {
                section.push_row(clip_property_row(
                    localizer,
                    property,
                    can_edit,
                    model.selected_clip,
                ));
            }
        }
        panel.push_section(section);
    }
}

fn push_typography_rows(
    section: &mut PropertySection,
    properties: &[InspectorEffectPropertyModel],
    model: &InspectorPanelModel,
    localizer: &Localizer,
    can_edit: bool,
) {
    let fields = [
        (BasicTitle::TEXT_PATH, None),
        (BasicTitle::FONT_FAMILY_PATH, None),
        (
            BasicTitle::FONT_SIZE_PATH,
            Some(BasicTitle::FONT_WEIGHT_PATH),
        ),
        (BasicTitle::FONT_STYLE_PATH, None),
        (
            BasicTitle::LINE_HEIGHT_PATH,
            Some(BasicTitle::TRACKING_PATH),
        ),
        (
            BasicTitle::HORIZONTAL_ALIGN_PATH,
            Some(BasicTitle::VERTICAL_ALIGN_PATH),
        ),
        (BasicTitle::FILL_PATH, None),
        (BasicTitle::REVEAL_PATH, None),
    ];
    for (first, second) in fields {
        let children = std::iter::once(first)
            .chain(second)
            .filter_map(|path| properties.iter().find(|property| property.path == path))
            .map(|property| {
                FlexChild::flex(
                    compact_field(
                        property,
                        model.selected_clip,
                        localizer,
                        can_edit,
                        &model.title_font_catalog,
                    ),
                    1.0,
                )
            })
            .collect::<Vec<_>>();
        if !children.is_empty() {
            section.push_row(
                PropertyRow::new(
                    "",
                    Box::new(
                        FlexContainer::row(children)
                            .stack_below(current_theme().spacing.inspector_field_height * 8.5)
                            .with_gap(current_theme().spacing.sm)
                            .with_align_items(AlignItems::Start),
                    ),
                )
                .with_label_width(0.0)
                .with_content_height(),
            );
        }
    }
    // A future definition may add other properties; they retain the generic
    // authoring path until the design gives them a dedicated placement.
    for property in properties {
        if !fields.iter().any(|(first, second)| {
            property.path == *first || second.is_some_and(|second| property.path == second)
        }) {
            section.push_row(clip_property_row(
                localizer,
                property,
                can_edit,
                model.selected_clip,
            ));
        }
    }
}

fn compact_field(
    property: &InspectorEffectPropertyModel,
    selection: Option<SelectedClipRef>,
    localizer: &Localizer,
    can_edit: bool,
    catalog: &TitleFontCatalogState,
) -> Box<dyn Widget> {
    let target = selection.map(|clip| InspectorPropertyTarget::Clip {
        clip_id: clip.clip_id,
        parameter: property.address.clone(),
    });
    let enabled = can_edit && target.is_some() && property.is_enabled();
    let marker_size = current_theme().spacing.inspector_marker_size;
    let label = Label::new(&property.label)
        .muted()
        .with_font_size(current_theme().typography.small.font_size)
        .with_padding(0.0, 0.0);
    // Keep paired fields aligned when only one of them has a reset or key.
    let inset = (marker_size - label.measure(LayoutConstraint::LOOSE).height).max(0.0) * 0.5;
    let mut title_children = vec![FlexChild::flex(
        Box::new(label.with_padding(0.0, inset)),
        1.0,
    )];
    if let (Some(state), Some(selection), Some(target)) =
        (property.keyframe_state, selection, target.as_ref())
    {
        let (icon, tooltip) = title_marker_icon(property, state, localizer);
        let mut marker = icon
            .icon_button()
            .expect("bundled title key marker")
            .with_size(current_theme().spacing.inspector_marker_size)
            .with_tooltip(tooltip)
            .enabled(enabled)
            .on_click(inspector_toggle_key_action(target));
        marker.set_control_inspection_key(Some(format!(
            "{}.key",
            title_field_key(selection.clip_id, &property.address)
        )));
        title_children.push(FlexChild::fixed(Box::new(marker)));
    }
    if property.can_reset {
        let reset = inspector_property_write_action(target.clone(), |parameter| {
            ParameterValueWrite::ResetToDefault { parameter }
        });
        let reset_button = AppIcon::Undo
            .icon_button()
            .expect("bundled reset icon")
            .with_size(marker_size)
            .with_tooltip(format!(
                "{} · {}",
                property.label,
                localizer.text("parameter-reset-to-default")
            ))
            .enabled(enabled && reset.is_some())
            .on_click(reset);
        title_children.push(FlexChild::fixed(Box::new(reset_button)));
    }
    let title = FlexContainer::row(title_children)
        .with_gap(current_theme().spacing.xs)
        .with_align_items(AlignItems::Center);
    let widget = if property.path == BasicTitle::FONT_FAMILY_PATH
        && let PropertyValue::Text(value) = &property.value
    {
        font_field(property, value, target, catalog, localizer, enabled)
    } else {
        field_widget(property, target, localizer, enabled)
    };
    Box::new(
        FlexContainer::column(vec![
            FlexChild::fixed(Box::new(title)),
            FlexChild::fixed(widget),
        ])
        .with_gap(current_theme().spacing.xs)
        .with_align_items(AlignItems::Stretch),
    )
}

fn font_field(
    property: &InspectorEffectPropertyModel,
    value: &str,
    target: Option<InspectorPropertyTarget>,
    catalog: &TitleFontCatalogState,
    localizer: &Localizer,
    enabled: bool,
) -> Box<dyn Widget> {
    let (items, feedback) = match catalog {
        TitleFontCatalogState::Ready(families) => {
            let options = families
                .iter()
                .map(|family| {
                    MenuItem::new(
                        family,
                        inspector_property_action(
                            target.clone(),
                            PropertyValue::Text(family.clone()),
                        ),
                    )
                    .checked(family == value)
                })
                .collect::<Vec<_>>();
            let missing = !families.iter().any(|family| family == value);
            (
                options,
                missing.then(|| localizer.text("inspector-font-current-missing")),
            )
        }
        TitleFontCatalogState::Unavailable(detail) => (
            Vec::new(),
            Some(localizer.format_text("inspector-font-catalog-unavailable", "error", detail)),
        ),
        TitleFontCatalogState::Unrequested | TitleFontCatalogState::Loading => (
            Vec::new(),
            Some(localizer.text("inspector-font-catalog-loading")),
        ),
    };
    let mut dropdown = Dropdown::new("", items).with_compact_trigger().with_max_visible_items(14);
    dropdown.set_enabled(enabled && !dropdown.items().is_empty());
    dropdown.set_accessibility_name(Some(localizer.text("inspector-font-catalog")));
    let key = target.as_ref().and_then(|target| match target {
        InspectorPropertyTarget::Clip { clip_id, parameter } => Some(format!(
            "inspector.title.{clip_id}.{}",
            parameter.animation_track_id
        )),
        _ => None,
    });
    let mut input =
        TextInput::new(&property.label)
            .with_text(value)
            .enabled(enabled)
            .on_commit(move |name| {
                inspector_property_action(target.clone(), PropertyValue::Text(name.to_owned()))
            });
    input.set_control_inspection_key(key);
    let mut children = vec![FlexChild::fixed(Box::new(
        FlexContainer::row(vec![
            FlexChild::flex(Box::new(input), 1.0),
            FlexChild::fixed(Box::new(dropdown)),
        ])
        .with_gap(current_theme().spacing.xs)
        .with_align_items(AlignItems::Center),
    ))];
    if let Some(feedback) = feedback {
        children.push(FlexChild::fixed(Box::new(
            Label::new(feedback)
                .muted()
                .with_font_size(current_theme().typography.small.font_size),
        )));
    }
    Box::new(
        FlexContainer::column(children)
            .with_gap(current_theme().spacing.xs)
            .with_align_items(AlignItems::Stretch),
    )
}

fn title_field_key(clip_id: ClipId, parameter: &AnimationParameterAddress) -> String {
    format!("inspector.title.{clip_id}.{}", parameter.animation_track_id)
}

fn title_marker_icon(
    property: &InspectorEffectPropertyModel,
    state: InspectorKeyframeState,
    localizer: &Localizer,
) -> (AppIcon, String) {
    let (icon, tooltip) = layer::marker_icon(state, localizer);
    (icon, format!("{} · {tooltip}", property.label))
}

/// Apply current-time title values and markers to the existing controls. A
/// focused numeric draft or open color picker keeps its active edit session.
pub(crate) fn update_inspector_title_widgets(
    root: &mut dyn Widget,
    properties: &[InspectorEffectPropertyModel],
    selection: SelectedClipRef,
    localizer: &Localizer,
) {
    let values = properties
        .iter()
        .filter_map(|property| {
            let state = property.keyframe_state?;
            let key = title_field_key(selection.clip_id, &property.address);
            let marker_key = format!("{key}.key");
            Some((key, marker_key, property, state))
        })
        .collect::<Vec<_>>();
    visit_inspector_widgets(root, &mut |widget| {
        if let Some(input) =
            widget.as_any_mut().and_then(|any| any.downcast_mut::<NumberInput<f32>>())
            && let Some((_, _, property, _)) = values
                .iter()
                .find(|(key, _, _, _)| input.control_inspection_key() == Some(key.as_str()))
            && let PropertyValue::Float(value) = property.value
        {
            input.set_unfocused_value(value);
        }
        if let Some(picker) =
            widget.as_any_mut().and_then(|any| any.downcast_mut::<ColorPickerTrigger>())
            && !picker.is_open()
            && let Some((_, _, property, _)) = values
                .iter()
                .find(|(key, _, _, _)| picker.control_inspection_key() == Some(key.as_str()))
            && let PropertyValue::Color(value) = property.value
            && picker.color() != value
        {
            picker.set_color(value);
        }
        if let Some(button) = widget.as_any_mut().and_then(|any| any.downcast_mut::<IconButton>())
            && let Some((_, _, property, state)) = values.iter().find(|(_, marker_key, _, _)| {
                button.control_inspection_key() == Some(marker_key.as_str())
            })
        {
            let (icon, tooltip) = title_marker_icon(property, *state, localizer);
            if let Ok(icon) = icon.vector_icon() {
                button.set_icon_and_tooltip(icon, tooltip);
            }
        }
    });
}

fn field_widget(
    property: &InspectorEffectPropertyModel,
    target: Option<InspectorPropertyTarget>,
    localizer: &Localizer,
    enabled: bool,
) -> Box<dyn Widget> {
    let inspection_key = target.as_ref().and_then(|target| match target {
        InspectorPropertyTarget::Clip { clip_id, parameter } => Some(format!(
            "inspector.title.{clip_id}.{}",
            parameter.animation_track_id
        )),
        _ => None,
    });
    match &property.value {
        PropertyValue::Float(value) => {
            let (_, (min, max)) = parameter_float_ranges(property);
            let suffix = match property.path.as_str() {
                BasicTitle::FONT_SIZE_PATH => "px",
                BasicTitle::TRACKING_PATH => "em",
                BasicTitle::LINE_HEIGHT_PATH => "×",
                _ => "",
            };
            let mut field = NumberInput::new(*value, min as f32, max as f32)
                .with_step(property.step.unwrap_or(1.0) as f32)
                .with_decimals(numeric_decimals(property.step, *value))
                .with_height(current_theme().spacing.inspector_field_height)
                .with_affixes("", suffix)
                .enabled(enabled)
                .on_edit(parameter_value_edit_adapter(Rc::new(move |value| {
                    inspector_property_channel_action(target.clone(), 0, f64::from(value))
                })));
            field.set_accessible_name(Some(property.label.clone()));
            field.set_control_inspection_key(inspection_key);
            Box::new(field)
        }
        PropertyValue::Int(value) => {
            let (_, (min, max)) = parameter_integer_ranges(property);
            let mut field = NumberInput::new(*value, min, max)
                .with_step(property.step.map_or(1, |value| value.round() as i64))
                .with_decimals(0)
                .with_height(current_theme().spacing.inspector_field_height)
                .enabled(enabled)
                .on_edit(parameter_value_edit_adapter(Rc::new(move |value| {
                    inspector_property_action(target.clone(), PropertyValue::Int(value))
                })));
            field.set_accessible_name(Some(property.label.clone()));
            field.set_control_inspection_key(inspection_key);
            Box::new(field)
        }
        PropertyValue::Color(value) => {
            let mut picker =
                color_picker_trigger(*value).enabled(enabled).on_change(move |color| {
                    inspector_property_action(target.clone(), PropertyValue::Color(color))
                });
            picker.set_control_inspection_key(inspection_key);
            picker.set_accessible_name(Some(property.label.clone()));
            Box::new(picker)
        }
        PropertyValue::Enum(value)
            if matches!(
                property.path.as_str(),
                BasicTitle::HORIZONTAL_ALIGN_PATH | BasicTitle::VERTICAL_ALIGN_PATH
            ) =>
        {
            if let Some(group) = alignment_group(property, value, target.as_ref(), enabled) {
                return Box::new(group);
            }
            inspector_property_value_widget(localizer, property, enabled, target)
        }
        _ => inspector_property_value_widget(localizer, property, enabled, target),
    }
}

fn alignment_group(
    property: &InspectorEffectPropertyModel,
    value: &str,
    target: Option<&InspectorPropertyTarget>,
    enabled: bool,
) -> Option<SegmentedButtonGroup> {
    let target = target?;
    let mut items = Vec::with_capacity(property.schema.enum_options.len());
    let mut selected = None;
    for option in &property.schema.enum_options {
        let icon = match (property.path.as_str(), option.key.as_str()) {
            (BasicTitle::HORIZONTAL_ALIGN_PATH, "left") => AppIcon::AlignLeft,
            (BasicTitle::HORIZONTAL_ALIGN_PATH, "center") => AppIcon::AlignCenter,
            (BasicTitle::HORIZONTAL_ALIGN_PATH, "right") => AppIcon::AlignRight,
            (BasicTitle::VERTICAL_ALIGN_PATH, "top") => AppIcon::AlignTop,
            (BasicTitle::VERTICAL_ALIGN_PATH, "center") => AppIcon::AlignMiddle,
            (BasicTitle::VERTICAL_ALIGN_PATH, "bottom") => AppIcon::AlignBottom,
            _ => return None,
        };
        let caption = property.enum_labels.get(&option.key).unwrap_or(&option.display_name);
        if option.key == value {
            selected = Some(items.len());
        }
        let action = inspector_property_action(
            Some(target.clone()),
            PropertyValue::Enum(option.key.clone()),
        )?;
        items.push(SegmentedButtonItem::new(caption, action).with_icon(icon.vector_icon().ok()?));
    }
    Some(
        SegmentedButtonGroup::new(items, selected?)
            .with_accessible_name(&property.label)
            .enabled(enabled),
    )
}
