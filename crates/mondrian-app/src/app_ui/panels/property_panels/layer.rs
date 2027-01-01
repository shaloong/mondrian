//! Inspector-specific layer composition. Generic fields/buttons keep text,
//! focus, pointer ownership and ValueEdit semantics. This adapter supplies
//! stable author targets, unit conversions, and the proportion-link policy.
use super::*;
use mondrian_ui_core::{LayoutConstraint, Point, Rect, Size, WidgetId};
use mondrian_ui_layout::AlignItems;
use mondrian_ui_widgets::IconButton;
use std::cell::Cell;

const SCALE_LIMIT_PERCENT: f64 = f32::MAX as f64 * 100.0;

pub(super) fn enabled_row(
    model: &InspectorPanelModel,
    localizer: &Localizer,
    can_edit: bool,
) -> PropertyRow {
    let selection = model.selected_clip;
    let enabled = Checkbox::new(localizer.text("inspector-clip-enabled"), model.enabled)
        .enabled(can_edit)
        .on_change(move |value| inspector_bool_action(selection, value));
    let mut controls = vec![FlexChild::flex(Box::new(enabled), 1.0)];
    if model.layer_curve.is_some() {
        let mut button = Button::new(localizer.text("inspector-animation-editor"))
            .minimal()
            .on_click(super::super::layer_curves::open_action());
        if let Ok(icon) = AppIcon::FullScreen.vector_icon() {
            button = button.with_leading_icon(icon);
        }
        controls.push(FlexChild::fixed(Box::new(button)));
    }
    PropertyRow::new("", Box::new(control_row(controls))).with_label_width(0.0)
}

pub(super) fn layer_section(
    model: &InspectorPanelModel,
    localizer: &Localizer,
    can_edit: bool,
) -> PropertySection {
    let layer = model.layer.as_ref().expect("visual layer section has a model");
    let selection = model.selected_clip;
    let parameters = &layer.parameters;
    // Designer labels remain localized. Only the four transform labels share
    // one compact lane; production effect rows retain their normal form width.
    let labels = [
        localizer.text("inspector-position"),
        localizer.text("inspector-scale"),
        localizer.text("inspector-rotation"),
        localizer.text("inspector-anchor"),
    ];
    let label_width = labels
        .iter()
        .map(|label| property_label(label).measure(LayoutConstraint::LOOSE).width)
        .fold(0.0_f32, f32::max);
    let mut section = PropertySection::new(localizer.text("inspector-layer"));
    let show =
        |parameter: &Option<InspectorVisualParameter>| parameter.is_some() || selection.is_none();
    if show(&parameters.position) {
        section.push_row(
            vector_row(
                &labels[0],
                layer.position,
                &parameters.position,
                selection,
                can_edit,
                localizer,
            )
            .with_label_width(label_width),
        );
    }
    if show(&parameters.scale) {
        let mut children = marker_children(&parameters.scale, selection, can_edit, localizer);
        children.push(FlexChild::flex(
            Box::new(ScaleFields::new(
                layer.scale_percent,
                &parameters.scale,
                selection,
                can_edit,
                model.scale_linked,
                localizer,
            )),
            1.0,
        ));
        section.push_row(
            PropertyRow::new(&labels[1], Box::new(control_row(children)))
                .with_label_width(label_width)
                .with_height(current_theme().spacing.inspector_field_height),
        );
    }
    if show(&parameters.rotation) {
        let mut children = marker_children(&parameters.rotation, selection, can_edit, localizer);
        let address = parameters.rotation.as_ref().map(|parameter| parameter.address.clone());
        let action: Rc<dyn Fn(f32) -> Option<Action>> = Rc::new(move |value| {
            inspector_parameter_action(selection, address.clone(), PropertyValue::Float(value))
        });
        let mut field = number_field(
            layer.rotation_degrees as f32,
            (-f32::MAX, f32::MAX),
            0.1,
            1,
            ("", "°"),
            can_edit && parameters.rotation.is_some(),
        )
        .on_edit(parameter_value_edit_adapter(action));
        bind_field(
            &mut field,
            selection,
            &parameters.rotation,
            "value",
            &labels[2],
        );
        children.push(FlexChild::flex(Box::new(field), 1.0));
        section.push_row(
            PropertyRow::new(&labels[2], Box::new(control_row(children)))
                .with_label_width(label_width)
                .with_height(current_theme().spacing.inspector_field_height),
        );
    }
    if show(&parameters.anchor) {
        section.push_row(
            vector_row(
                &labels[3],
                layer.anchor,
                &parameters.anchor,
                selection,
                can_edit,
                localizer,
            )
            .with_label_width(label_width),
        );
    }
    if show(&parameters.opacity) {
        let label = localizer.text("inspector-opacity");
        let address = parameters.opacity.as_ref().map(|parameter| parameter.address.clone());
        let action: Rc<dyn Fn(f64) -> Option<Action>> = Rc::new(move |value| {
            inspector_parameter_action(
                selection,
                address.clone(),
                PropertyValue::Float((value / 100.0) as f32),
            )
        });
        let mut field = number_field(
            layer.opacity_percent,
            (0.0, 100.0),
            1.0,
            0,
            ("", "%"),
            can_edit && parameters.opacity.is_some(),
        )
        .on_edit(parameter_value_edit_adapter(action));
        bind_field(&mut field, selection, &parameters.opacity, "value", &label);
        if let (Some(clip), Some(blend)) = (selection, model.blend_mode.as_ref()) {
            let mut header = vec![FlexChild::fixed(Box::new(property_label(&label)))];
            header.extend(marker_children(
                &parameters.opacity,
                selection,
                can_edit,
                localizer,
            ));
            let opacity_column = FlexContainer::column(vec![
                FlexChild::fixed(Box::new(control_row(header))),
                FlexChild::fixed(Box::new(field)),
            ])
            .with_gap(current_theme().spacing.xs)
            .with_align_items(AlignItems::Stretch);
            let blend_label = property_label(&blend.row_label);
            let header_height = current_theme().spacing.inspector_marker_size;
            let inset = (header_height - blend_label.measure(LayoutConstraint::LOOSE).height)
                .max(0.0)
                * 0.5;
            let blend_column = FlexContainer::column(vec![
                FlexChild::fixed(Box::new(blend_label.with_padding(0.0, inset))),
                FlexChild::flex(
                    Box::new(inspector_blend_mode_dropdown(blend, clip.clip_id, can_edit)),
                    1.0,
                ),
            ])
            .with_gap(current_theme().spacing.xs)
            .with_align_items(AlignItems::Stretch);
            let content = FlexContainer::row(vec![
                FlexChild::flex(Box::new(opacity_column), 1.0),
                FlexChild::flex(Box::new(blend_column), 2.0),
            ])
            .stack_below(current_theme().spacing.inspector_field_height * 7.0)
            .with_max_width(current_theme().spacing.inspector_field_height * 13.0)
            .with_gap(current_theme().spacing.sm)
            .with_align_items(AlignItems::Stretch);
            section.push_row(
                PropertyRow::new("", Box::new(content))
                    .with_label_width(0.0)
                    .with_content_height(),
            );
        } else {
            let mut children = marker_children(&parameters.opacity, selection, can_edit, localizer);
            children.push(FlexChild::flex(Box::new(field), 1.0));
            section.push_row(
                PropertyRow::new(label, Box::new(control_row(children)))
                    .with_height(current_theme().spacing.inspector_field_height),
            );
        }
    }
    section.push_row(enabled_row(model, localizer, can_edit));
    if model.shows_tint {
        let mut tint = color_picker_trigger(model.tint).enabled(can_edit);
        tint.picker_mut().set_area_mode(model.tint_area_mode);
        section.push_row(PropertyRow::new(
            localizer.text("inspector-color"),
            Box::new(tint.on_change(move |color| inspector_color_action(selection, color))),
        ));
    }
    section
}

fn property_label(text: &str) -> Label {
    Label::new(text)
        .muted()
        .with_font_size(current_theme().typography.small.font_size)
        .with_padding(0.0, 0.0)
}

fn control_row(children: Vec<FlexChild>) -> FlexContainer {
    FlexContainer::row(children)
        .with_max_width(current_theme().spacing.inspector_field_height * 11.0)
        .with_gap(current_theme().spacing.sm)
        .with_align_items(AlignItems::Center)
}

fn number_field<T: mondrian_ui_widgets::NumberInputValue>(
    value: T,
    range: (T, T),
    step: T,
    decimals: usize,
    affixes: (&str, &str),
    editable: bool,
) -> NumberInput<T> {
    NumberInput::new(value, range.0, range.1)
        .with_height(current_theme().spacing.inspector_field_height)
        .with_width(72.0)
        .with_step(step)
        .with_decimals(decimals)
        .with_affixes(affixes.0, affixes.1)
        .enabled(editable)
}

fn field_key(clip: SelectedClipRef, parameter: &InspectorVisualParameter, part: &str) -> String {
    format!(
        "inspector.layer.{}.{}.{}.{}",
        clip.clip_id, parameter.address.animation_track_id, parameter.address.parameter_id, part
    )
}

fn bind_field<T: mondrian_ui_widgets::NumberInputValue>(
    field: &mut NumberInput<T>,
    selection: Option<SelectedClipRef>,
    parameter: &Option<InspectorVisualParameter>,
    part: &str,
    name: &str,
) {
    field.set_accessible_name(Some(name.to_owned()));
    if let (Some(clip), Some(parameter)) = (selection, parameter) {
        field.set_control_inspection_key(Some(field_key(clip, parameter, part)));
    }
}

pub(super) fn marker_icon(
    state: InspectorKeyframeState,
    localizer: &Localizer,
) -> (AppIcon, String) {
    match state {
        InspectorKeyframeState::Static => (
            AppIcon::KeyframeStatic,
            localizer.text("inspector-keyframe-static"),
        ),
        InspectorKeyframeState::Animated => (
            AppIcon::KeyframeEmpty,
            localizer.text("inspector-keyframe-animated"),
        ),
        InspectorKeyframeState::Current => (
            AppIcon::KeyframeFilled,
            localizer.text("inspector-keyframe-current"),
        ),
    }
}

fn marker_children(
    parameter: &Option<InspectorVisualParameter>,
    selection: Option<SelectedClipRef>,
    editable: bool,
    localizer: &Localizer,
) -> Vec<FlexChild> {
    let (Some(parameter), Some(clip)) = (parameter, selection) else {
        return Vec::new();
    };
    let Some(state) = parameter.keyframe else {
        return Vec::new();
    };
    let (icon, tooltip) = marker_icon(state, localizer);
    let action = inspector_toggle_key_action(&InspectorPropertyTarget::Clip {
        clip_id: clip.clip_id,
        parameter: parameter.address.clone(),
    });
    let mut button = icon
        .icon_button()
        .expect("bundled keyframe marker")
        .with_size(current_theme().spacing.inspector_marker_size)
        .with_tooltip(tooltip)
        .enabled(editable)
        .on_click(action);
    button.set_control_inspection_key(Some(field_key(clip, parameter, "key")));
    vec![FlexChild::fixed(Box::new(button))]
}

fn vector_row(
    label: &str,
    values: [f64; 2],
    parameter: &Option<InspectorVisualParameter>,
    selection: Option<SelectedClipRef>,
    can_edit: bool,
    localizer: &Localizer,
) -> PropertyRow {
    let mut children = marker_children(parameter, selection, can_edit, localizer);
    for (index, axis) in ["X", "Y"].into_iter().enumerate() {
        let address = parameter.as_ref().map(|parameter| parameter.address.clone());
        let action: Rc<dyn Fn(f32) -> Option<Action>> = Rc::new(move |value| {
            inspector_parameter_channel_action(selection, address.clone(), index, f64::from(value))
        });
        let mut field = number_field(
            values[index] as f32,
            (-f32::MAX, f32::MAX),
            1.0,
            0,
            (axis, ""),
            can_edit && parameter.is_some(),
        )
        .on_edit(parameter_value_edit_adapter(action));
        bind_field(
            &mut field,
            selection,
            parameter,
            axis,
            &format!("{label} {axis}"),
        );
        children.push(FlexChild::flex(Box::new(field), 1.0));
    }
    PropertyRow::new(label, Box::new(control_row(children)))
        .with_height(current_theme().spacing.inspector_field_height)
}

/// The editable visible proportion is captured once for an entire drag. It
/// lives in this UI control, while actual scale values remain in the Clip.
struct ScaleFields {
    row: FlexContainer,
    basis: Rc<Cell<[f64; 2]>>,
    basis_key: Option<String>,
}

impl ScaleFields {
    fn new(
        values: [f64; 2],
        parameter: &Option<InspectorVisualParameter>,
        selection: Option<SelectedClipRef>,
        can_edit: bool,
        linked: bool,
        localizer: &Localizer,
    ) -> Self {
        let basis = Rc::new(Cell::new(values));
        let mut children = Vec::new();
        for (index, axis) in ["X", "Y"].into_iter().enumerate() {
            if index == 1 {
                let (icon, tooltip) = if linked {
                    (AppIcon::Link, localizer.text("inspector-scale-unlink"))
                } else {
                    (AppIcon::UnlinkAxes, localizer.text("inspector-scale-link"))
                };
                let action =
                    crate::app::ui_actions::app_shell_inspector_scale_link_changed_action(!linked);
                let mut link = icon
                    .icon_button()
                    .expect("bundled scale link")
                    .with_size(current_theme().spacing.inspector_marker_size)
                    .with_tooltip(tooltip)
                    .enabled(can_edit && parameter.is_some())
                    .on_click(action);
                if let (Some(clip), Some(parameter)) = (selection, parameter) {
                    link.set_control_inspection_key(Some(field_key(clip, parameter, "link")));
                }
                children.push(FlexChild::fixed(Box::new(link)));
            }
            let action_basis = Rc::clone(&basis);
            let origin = Rc::new(Cell::new(None));
            let gesture_origin = Rc::clone(&origin);
            let address = parameter.as_ref().map(|parameter| parameter.address.clone());
            let action: Rc<dyn Fn(f64) -> Option<Action>> = Rc::new(move |value| {
                let clip = selection?;
                let parameter = address.clone()?;
                let channel_values = if linked {
                    proportional_scale_channels(
                        gesture_origin.get().unwrap_or_else(|| action_basis.get()),
                        index,
                        value,
                    )
                } else {
                    vec![(index, value / 100.0)]
                };
                Some(clip_write_parameter_values_action(
                    ClipWriteParameterValuesPayload {
                        clip_id: clip.clip_id,
                        writes: vec![ParameterValueWrite::Channels { parameter, channel_values }],
                    },
                ))
            });
            let adapter = parameter_value_edit_adapter(action);
            let current_basis = Rc::clone(&basis);
            let mut field = number_field(
                values[index],
                (-SCALE_LIMIT_PERCENT, SCALE_LIMIT_PERCENT),
                1.0,
                0,
                (axis, "%"),
                can_edit && parameter.is_some(),
            )
            .on_edit(move |phase, value| {
                if matches!(phase, mondrian_ui_widgets::ValueEdit::Begin(_)) {
                    origin.set(Some(current_basis.get()));
                }
                let action = adapter(phase, value);
                if matches!(
                    phase,
                    mondrian_ui_widgets::ValueEdit::Finish(_)
                        | mondrian_ui_widgets::ValueEdit::Cancel(_)
                ) {
                    origin.set(None);
                }
                action
            });
            bind_field(
                &mut field,
                selection,
                parameter,
                axis,
                &format!("{} {axis}", localizer.text("inspector-scale")),
            );
            children.push(FlexChild::flex(Box::new(field), 1.0));
        }
        Self {
            row: control_row(children),
            basis,
            basis_key: selection
                .zip(parameter.as_ref())
                .map(|(clip, parameter)| field_key(clip, parameter, "link")),
        }
    }
}

fn proportional_scale_channels(basis: [f64; 2], axis: usize, requested: f64) -> Vec<(usize, f64)> {
    let other = 1 - axis;
    let old = basis[axis];
    let sibling = basis[other];
    let requested = requested.clamp(-SCALE_LIMIT_PERCENT, SCALE_LIMIT_PERCENT);
    if old == 0.0 {
        // A zero vector has no proportion. A degenerate single axis defines a
        // new visible proportion without inventing a stored historical ratio.
        let mut values = vec![(axis, requested / 100.0)];
        if sibling == 0.0 {
            values.push((other, requested / 100.0));
        }
        return values;
    }
    let ratio = sibling / old;
    let limit = SCALE_LIMIT_PERCENT / ratio.abs().max(1.0);
    let value = requested.clamp(-limit, limit);
    vec![
        (axis, value / 100.0),
        (
            other,
            (value * ratio).clamp(-SCALE_LIMIT_PERCENT, SCALE_LIMIT_PERCENT) / 100.0,
        ),
    ]
}

impl Widget for ScaleFields {
    fn id(&self) -> WidgetId {
        self.row.id()
    }
    fn measure(&self, constraint: LayoutConstraint) -> Size {
        self.row.measure(constraint)
    }
    fn layout(&mut self, bounds: Rect) {
        self.row.layout(bounds);
    }
    fn event(
        &mut self,
        event: &mondrian_ui_core::UiEvent,
        ctx: &mut mondrian_ui_core::widget::EventContext,
    ) -> mondrian_ui_core::EventResult {
        self.row.event(event, ctx)
    }
    fn paint(&self, ctx: &mut mondrian_ui_core::widget::PaintContext) {
        self.row.paint(ctx);
    }
    fn hit_test(&self, point: Point) -> bool {
        self.row.hit_test(point)
    }
    fn child_count(&self) -> usize {
        self.row.child_count()
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.row.child(index)
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        self.row.child_mut(index)
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// Refresh the canonical numeric/marker projection without rebuilding a focused
/// text field, a captured drag, or an unrelated plug-in panel.
pub(crate) fn update_inspector_layer_widgets(
    root: &mut dyn Widget,
    layer: &InspectorLayerModel,
    selection: SelectedClipRef,
    localizer: &Localizer,
) {
    let parameters = &layer.parameters;
    let basis_key = parameters
        .scale
        .as_ref()
        .map(|parameter| field_key(selection, parameter, "link"));
    let mut scalar32 = Vec::with_capacity(5);
    let mut scalar64 = Vec::with_capacity(3);
    let mut markers = Vec::with_capacity(5);
    for (parameter, values) in [
        (&parameters.position, layer.position),
        (&parameters.anchor, layer.anchor),
    ] {
        if let Some(parameter) = parameter {
            scalar32.extend(
                ["X", "Y"]
                    .into_iter()
                    .zip(values)
                    .map(|(part, value)| (field_key(selection, parameter, part), value as f32)),
            );
        }
    }
    if let Some(parameter) = &parameters.rotation {
        scalar32.push((
            field_key(selection, parameter, "value"),
            layer.rotation_degrees as f32,
        ));
    }
    if let Some(parameter) = &parameters.scale {
        scalar64.extend(
            ["X", "Y"]
                .into_iter()
                .zip(layer.scale_percent)
                .map(|(part, value)| (field_key(selection, parameter, part), value)),
        );
    }
    if let Some(parameter) = &parameters.opacity {
        scalar64.push((
            field_key(selection, parameter, "value"),
            layer.opacity_percent,
        ));
    }
    for parameter in [
        &parameters.position,
        &parameters.scale,
        &parameters.rotation,
        &parameters.anchor,
        &parameters.opacity,
    ]
    .into_iter()
    .flatten()
    {
        if let Some(state) = parameter.keyframe {
            markers.push((field_key(selection, parameter, "key"), state));
        }
    }
    visit_inspector_widgets(root, &mut |widget| {
        if let Some(pair) = widget.as_any_mut().and_then(|any| any.downcast_mut::<ScaleFields>())
            && basis_key.is_some()
            && pair.basis_key == basis_key
        {
            pair.basis.set(layer.scale_percent);
        }
        if let Some(input) =
            widget.as_any_mut().and_then(|any| any.downcast_mut::<NumberInput<f32>>())
            && let Some((_, value)) = scalar32
                .iter()
                .find(|(key, _)| input.control_inspection_key() == Some(key.as_str()))
        {
            input.set_unfocused_value(*value);
        }
        if let Some(input) =
            widget.as_any_mut().and_then(|any| any.downcast_mut::<NumberInput<f64>>())
            && let Some((_, value)) = scalar64
                .iter()
                .find(|(key, _)| input.control_inspection_key() == Some(key.as_str()))
        {
            input.set_unfocused_value(*value);
        }
        if let Some(button) = widget.as_any_mut().and_then(|any| any.downcast_mut::<IconButton>())
            && let Some((_, state)) = markers
                .iter()
                .find(|(key, _)| button.control_inspection_key() == Some(key.as_str()))
        {
            let (icon, tooltip) = marker_icon(*state, localizer);
            if let Ok(icon) = icon.vector_icon() {
                button.set_icon_and_tooltip(icon, tooltip);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_scale_preserves_signed_proportions_across_zero_and_extreme_requests() {
        let basis = [150.0, -75.0];
        for (axis, requested, expected) in [
            (0, 300.0, [3.0, -1.5]),
            (0, -300.0, [-3.0, 1.5]),
            (1, 150.0, [-3.0, 1.5]),
            (1, 0.0, [0.0, 0.0]),
        ] {
            let written = proportional_scale_channels(basis, axis, requested);
            let mut actual = [0.0; 2];
            for (index, value) in written {
                actual[index] = value;
            }
            assert_eq!(actual, expected);
        }
        assert_eq!(
            proportional_scale_channels([0.0, 0.0], 0, 125.0),
            vec![(0, 1.25), (1, 1.25)]
        );
        assert_eq!(
            proportional_scale_channels([0.0, 125.0], 0, 50.0),
            vec![(0, 0.5)]
        );
        let bounded = proportional_scale_channels([1.0, 1000.0], 0, SCALE_LIMIT_PERCENT);
        assert!(bounded
            .iter()
            .all(|(_, value)| value.is_finite() && value.abs() <= f32::MAX as f64));
        assert!((bounded[1].1 / bounded[0].1 - 1000.0).abs() < 0.001);
    }
}
