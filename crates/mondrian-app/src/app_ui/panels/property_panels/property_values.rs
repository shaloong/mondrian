use super::*;

pub(in crate::app_ui::panels) fn inspector_property_row(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
    current_key: Option<bool>,
) -> PropertyRow {
    inspector_property_row_with_masks(localizer, property, can_edit, target, current_key, &[])
}

pub(in crate::app_ui::panels) fn inspector_property_row_with_masks(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
    current_key: Option<bool>,
    masks: &[InspectorMaskModel],
) -> PropertyRow {
    let value = inspector_property_value_widget_with_masks(
        localizer,
        property,
        can_edit,
        target.clone(),
        masks,
    );
    let value: Box<dyn Widget> = if let Some((current, toggle)) =
        current_key.zip(target.as_ref().and_then(inspector_toggle_key_action))
    {
        Box::new(
            FlexContainer::row(vec![
                FlexChild::flex(value, 1.0),
                FlexChild::fixed(Box::new(
                    (if current {
                        AppIcon::KeyframeFilled
                    } else {
                        AppIcon::KeyframeEmpty
                    })
                    .icon_button()
                    .expect("bundled keyframe icon")
                    .with_size(current_theme().spacing.inspector_marker_size)
                    .with_tooltip(localizer.text(if current {
                        "inspector-keyframe-current"
                    } else {
                        "inspector-keyframe-animated"
                    }))
                    .enabled(can_edit)
                    .on_click(Some(toggle)),
                )),
            ])
            .with_gap(4.0),
        )
    } else {
        value
    };
    let label = if let PropertyValue::Curve(curve) = &property.value {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("label", property.label.as_str());
        args.set("count", curve.points().len() as i64);
        args.set(
            "maximum",
            mondrian_core::automation::MAX_NORMALIZED_CURVE_POINTS as i64,
        );
        localizer.format("curve-point-count-label", Some(&args))
    } else {
        parameter_label_with_unit(&property.label, property.schema.unit, localizer)
    };
    let reset = inspector_property_write_action(target.clone(), |parameter| {
        ParameterValueWrite::ResetToDefault { parameter }
    });
    let value = Box::new(
        FlexContainer::row(vec![
            FlexChild::flex(value, 1.0),
            FlexChild::fixed(Box::new(
                AppIcon::Undo
                    .icon_button()
                    .expect("bundled reset icon")
                    .with_size(current_theme().spacing.inspector_marker_size)
                    .with_tooltip(localizer.text("parameter-reset-to-default"))
                    .enabled(can_edit && property.can_reset && reset.is_some())
                    .on_click(reset),
            )),
        ])
        .with_gap(current_theme().spacing.xs)
        .with_align_items(AlignItems::Center),
    );
    let row = PropertyRow::new(label, value);
    let height = if matches!(&target, Some(InspectorPropertyTarget::Clip { .. }))
        && property.path == mondrian_core::BasicTitle::TEXT_PATH
    {
        Some(92.0)
    } else {
        effect_property_row_height(&property.value)
    };
    if let Some(height) = height {
        row.with_height(height)
    } else if property.schema.text_mode == Some(mondrian_core::ParameterTextMode::MultiLine)
        || matches!(property.value, PropertyValue::ParametricCurves(_))
    {
        row.with_content_height()
    } else {
        row
    }
}

pub(in crate::app_ui::panels) fn effect_property_row_height(value: &PropertyValue) -> Option<f32> {
    let components: usize = match value {
        PropertyValue::Curve(_) => return Some(150.0),
        PropertyValue::QualifierSamples(samples) => {
            return Some((samples.samples().len() as f32 + 1.0) * 34.0);
        }
        PropertyValue::MaskCorrespondencePoints(points) => {
            return Some((3.0 * points.points().len() as f32 + 1.0) * 34.0);
        }
        PropertyValue::Vec2(_) | PropertyValue::DoubleVec2(_) | PropertyValue::IntVec2(_) => 2,
        PropertyValue::Vec3(_)
        | PropertyValue::DoubleVec3(_)
        | PropertyValue::DoubleRgb(_)
        | PropertyValue::IntVec3(_) => 3,
        PropertyValue::Vec4(_) | PropertyValue::DoubleColor(_) => 4,
        _ => return None,
    };
    Some(components as f32 * 30.0 + components.saturating_sub(1) as f32 * 4.0)
}

/// Build a typed value widget for one effect property row.
///
/// Widget construction depends on the `PropertyValue` variant present in the
/// snapshot. The returned widget dispatches a stable-address visual Effect
/// Product Action through the unique external codec.
#[cfg(test)]
pub(in crate::app_ui::panels) fn effect_property_value_widget(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
) -> Box<dyn Widget> {
    inspector_property_value_widget(
        localizer,
        property,
        can_edit,
        selection.map(|selection| InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter: property.address.clone(),
        }),
    )
}

pub(in crate::app_ui::panels) fn inspector_property_value_widget(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
) -> Box<dyn Widget> {
    inspector_property_value_widget_with_masks(localizer, property, can_edit, target, &[])
}

pub(in crate::app_ui::panels) fn inspector_property_value_widget_with_masks(
    localizer: &Localizer,
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
    masks: &[InspectorMaskModel],
) -> Box<dyn Widget> {
    let can_edit = can_edit && target.is_some();
    match &property.value {
        PropertyValue::Bool(value) => Box::new(
            Checkbox::new(&property.label, *value).enabled(can_edit).on_change(move |v| {
                inspector_property_action(target.clone(), PropertyValue::Bool(v))
            }),
        ),
        PropertyValue::Float(value) => {
            let ((min, max), (hard_min, hard_max)) = parameter_float_ranges(property);

            numeric_slider_input_control_with_hard_range(
                f64::from(*value),
                min,
                max,
                hard_min,
                hard_max,
                property.step.filter(|step| step.is_finite() && *step > 0.0),
                numeric_decimals(property.step, *value),
                can_edit,
                move |v: f64| {
                    inspector_property_channel_action(
                        target.clone(),
                        0,
                        v.clamp(hard_min, hard_max),
                    )
                },
            )
        }
        PropertyValue::Double(value) => {
            let ((min, max), (hard_min, hard_max)) = parameter_double_ranges(property);

            numeric_slider_input_control_with_hard_range(
                *value,
                min,
                max,
                hard_min,
                hard_max,
                property.step.filter(|step| step.is_finite() && *step > 0.0),
                property.step.map_or(2, decimal_places_for_step),
                can_edit,
                move |v: f64| inspector_property_action(target.clone(), PropertyValue::Double(v)),
            )
        }
        PropertyValue::Int(value) => {
            let ((min, max), (hard_min, hard_max)) = parameter_integer_ranges(property);

            numeric_slider_input_control_with_hard_range(
                *value,
                min,
                max,
                hard_min,
                hard_max,
                Some(
                    property
                        .step
                        .filter(|step| step.is_finite() && *step >= 1.0)
                        .map_or(1, |step| step.round() as i64),
                ),
                0,
                can_edit,
                move |v: i64| inspector_property_action(target.clone(), PropertyValue::Int(v)),
            )
        }
        PropertyValue::Color(value) => {
            let mut trigger = color_picker_trigger(*value).enabled(can_edit);
            if mondrian_effects::integrated_color::is_hdr_wheel_color(&property.schema.parameter_id)
            {
                trigger
                    .picker_mut()
                    .set_area_mode(mondrian_ui_widgets::ColorPickerAreaMode::Wheel);
            }
            Box::new(trigger.on_change(move |color| {
                inspector_property_action(target.clone(), PropertyValue::Color(color))
            }))
        }
        PropertyValue::Bytes(bytes) => {
            Box::new(Label::new(format!("{} B", bytes.as_slice().len())))
        }
        PropertyValue::Text(value) => {
            if !property.enum_labels.is_empty() {
                let (label, items) = inspector_choice_menu(property, value, target.as_ref());
                return Box::new(
                    Dropdown::new(label, items)
                        .with_control_inspection_key(
                            target.as_ref().and_then(inspector_choice_control_key),
                        )
                        .enabled(can_edit && property.enum_labels.len() > 1),
                );
            }
            let text = value.clone();
            if matches!(&target, Some(InspectorPropertyTarget::Clip { .. }))
                && property.schema.parameter_id
                    == mondrian_core::ParameterId::new_static("mondrian.title.text")
            {
                return Box::new(
                    MultilineTextInput::new(&property.label)
                        .with_text(text)
                        .min_lines(3)
                        .enabled(can_edit)
                        .on_change(move |text| {
                            inspector_property_action(
                                target.clone(),
                                PropertyValue::Text(text.to_owned()),
                            )
                        }),
                );
            }
            if property.schema.text_mode == Some(mondrian_core::ParameterTextMode::MultiLine) {
                Box::new(
                    MultilineTextInput::new(&property.label)
                        .with_text(text)
                        .min_lines(3)
                        .enabled(can_edit)
                        .on_commit(move |text| {
                            inspector_property_action(
                                target.clone(),
                                PropertyValue::Text(text.to_owned()),
                            )
                        }),
                )
            } else {
                Box::new(
                    TextInput::new(&property.label).with_text(text).enabled(can_edit).on_commit(
                        move |text| {
                            inspector_property_action(
                                target.clone(),
                                PropertyValue::Text(text.to_string()),
                            )
                        },
                    ),
                )
            }
        }
        PropertyValue::Enum(value) => {
            let (label, items) = inspector_choice_menu(property, value, target.as_ref());
            Box::new(
                Dropdown::new(label, items)
                    .with_control_inspection_key(
                        target.as_ref().and_then(inspector_choice_control_key),
                    )
                    .enabled(can_edit),
            )
        }
        PropertyValue::Resource(reference) => {
            let label = match reference {
                ParameterResourceReference::Unbound => localizer.text("resource-unbound"),
                ParameterResourceReference::ExternalFile { path } => path.display().to_string(),
                ParameterResourceReference::ProjectAsset { .. } => {
                    localizer.text("resource-project-asset")
                }
                ParameterResourceReference::Uri { uri } => uri.clone(),
            };
            let action = target.map(|target| {
                crate::app_ui::resource_dialog::ResourceEditorAction::Open { target }.action()
            });
            Box::new(Button::new(label).enabled(can_edit && action.is_some()).on_click(action))
        }
        PropertyValue::Curve(curve) => {
            let points = curve
                .points()
                .iter()
                .map(|point| CurvePoint::new(point.x, f64::from(point.y)))
                .collect();

            Box::new(
                CurveEditor::with_points(points)
                    .with_view_key(
                        target.as_ref().and_then(|target| serde_json::to_string(target).ok()),
                    )
                    .with_keyboard_help(
                        localizer.text("curve-editor-name"),
                        localizer.text(if can_edit {
                            "curve-editor-shape-keyboard-help"
                        } else {
                            "curve-editor-read-only-keyboard-help"
                        }),
                    )
                    .with_point_insertion_limit(
                        mondrian_core::automation::MAX_NORMALIZED_CURVE_POINTS,
                    )
                    .editable(can_edit)
                    .on_value_edit(move |phase, points| {
                        use mondrian_ui_widgets::ValueEdit;
                        match phase {
                            ValueEdit::Finish(gesture_id) => {
                                return Some(
                                    ParameterGestureAction::Finish { gesture_id }.action(),
                                );
                            }
                            ValueEdit::Cancel(gesture_id) => {
                                return Some(
                                    ParameterGestureAction::Cancel { gesture_id }.action(),
                                );
                            }
                            _ => {}
                        }
                        let curve = NormalizedCurve::new(
                            points
                                .iter()
                                .map(|point| NormalizedCurvePoint::new(point.x, point.y as f32))
                                .collect(),
                        )
                        .ok()?;
                        let action =
                            inspector_property_action(target.clone(), PropertyValue::Curve(curve))?;
                        let edit = ParameterGestureEdit::from_action(&action)?;
                        Some(match phase {
                            ValueEdit::Single => action,
                            ValueEdit::Begin(gesture_id) => {
                                ParameterGestureAction::Begin { gesture_id, edit }.action()
                            }
                            ValueEdit::Update(gesture_id) => {
                                ParameterGestureAction::Update { gesture_id, edit }.action()
                            }
                            ValueEdit::Finish(_) | ValueEdit::Cancel(_) => return None,
                        })
                    }),
            )
        }
        PropertyValue::ParametricCurves(curves) => super::super::parametric_editor::editor(
            localizer,
            curves,
            property
                .parametric_channel_labels
                .as_ref()
                .map_or(&[], |labels| labels.as_slice()),
            property.parametric_background.as_deref(),
            property.parametric_selection,
            target,
            can_edit,
        ),
        PropertyValue::QualifierSamples(samples) => {
            qualifier_sample_editor(localizer, samples, can_edit, target)
        }
        PropertyValue::DoubleVec2(value) => {
            vector_property_widget(&["X", "Y"], value, property, can_edit, target)
        }
        PropertyValue::DoubleVec3(value) => {
            vector_property_widget(&["X", "Y", "Z"], value, property, can_edit, target)
        }
        PropertyValue::DoubleRgb(value) => {
            vector_property_widget(&["R", "G", "B"], value, property, can_edit, target)
        }
        PropertyValue::DoubleColor(value) => {
            vector_property_widget(&["R", "G", "B", "A"], value, property, can_edit, target)
        }
        PropertyValue::IntVec2(value) => vector_property_widget(
            &["X", "Y"],
            &value.map(f64::from),
            property,
            can_edit,
            target,
        ),
        PropertyValue::IntVec3(value) => vector_property_widget(
            &["X", "Y", "Z"],
            &value.map(f64::from),
            property,
            can_edit,
            target,
        ),
        PropertyValue::Vec2(value) => vector_property_widget(
            &["X", "Y"],
            &[f64::from(value.x), f64::from(value.y)],
            property,
            can_edit,
            target,
        ),
        PropertyValue::Vec3(value) => vector_property_widget(
            &["X", "Y", "Z"],
            &[f64::from(value.x), f64::from(value.y), f64::from(value.z)],
            property,
            can_edit,
            target,
        ),
        PropertyValue::Vec4(value) => vector_property_widget(
            &["X", "Y", "Z", "W"],
            &value.map(f64::from),
            property,
            can_edit,
            target,
        ),
        PropertyValue::VisualSource(reference) => {
            let label = match reference {
                mondrian_core::VisualSourceReference::Unbound
                    if mondrian_effects::video_collage_source_position(
                        &property.schema.parameter_id,
                    )
                    .is_some() =>
                {
                    localizer.text("video-collage-source-current-layer")
                }
                mondrian_core::VisualSourceReference::Unbound
                    if property.schema.parameter_id.as_str()
                        == "mondrian.effect.builtin.glass.bump_map" =>
                {
                    localizer.text("glass-bump-source-current-layer")
                }
                mondrian_core::VisualSourceReference::Unbound => localizer.text("resource-unbound"),
                mondrian_core::VisualSourceReference::Asset { .. } => {
                    localizer.text("visual-source-selected-asset")
                }
                mondrian_core::VisualSourceReference::Clip { .. } => {
                    localizer.text("visual-source-selected-clip")
                }
                mondrian_core::VisualSourceReference::Sequence { .. } => {
                    localizer.text("visual-source-selected-sequence")
                }
            };
            let action = matches!(
                target,
                Some(
                    InspectorPropertyTarget::Clip { .. }
                        | InspectorPropertyTarget::Effect { .. }
                        | InspectorPropertyTarget::Mask { .. }
                )
            )
            .then(|| {
                crate::app_ui::resource_dialog::ResourceEditorAction::Open {
                    target: target.clone().expect("matched clip-scoped target"),
                }
                .action()
            });
            Box::new(Button::new(label).enabled(can_edit && action.is_some()).on_click(action))
        }
        PropertyValue::MaskReference(reference) => {
            let mut occurrences = std::collections::HashMap::with_capacity(masks.len());
            for mask in masks {
                *occurrences.entry(mask.mask_id).or_insert(0) += 1;
            }
            let unbound = localizer.text(
                if property.schema.parameter_id.as_str()
                    == "mondrian.effect.builtin.object_removal.target_mask"
                {
                    "object-removal-all-enabled-masks"
                } else {
                    "mask-reference-unbound"
                },
            );
            let action =
                |id| inspector_property_action(target.clone(), PropertyValue::MaskReference(id));
            let mut items =
                vec![MenuItem::new(unbound.clone(), action(None)).checked(reference.is_none())];
            let mut selected_label = None;
            for mask in masks {
                if !mask.enabled || occurrences[&mask.mask_id] != 1 {
                    continue;
                }
                let id = Some(mask.mask_id);
                if id == *reference {
                    selected_label = Some(mask.label.clone());
                }
                items.push(MenuItem::new(mask.label.clone(), action(id)).checked(id == *reference));
            }
            let label = selected_label.unwrap_or_else(|| {
                if reference.is_some() {
                    localizer.text("mask-reference-unavailable")
                } else {
                    unbound
                }
            });
            Box::new(Dropdown::new(label, items).enabled(can_edit))
        }
        PropertyValue::MaskCorrespondencePoints(points) => {
            mask_correspondence_editor(localizer, points, can_edit, target)
        }
    }
}

fn mask_correspondence_editor(
    localizer: &Localizer,
    points: &mondrian_core::MaskCorrespondencePoints,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
) -> Box<dyn Widget> {
    use mondrian_core::{MaskCorrespondenceInterpolation, MaskCorrespondencePoint};

    let action = |points| mask_correspondence_action(target.clone(), points);
    let add = points.with_inserted_midpoint().and_then(|updated| {
        inspector_property_action(
            target.clone(),
            PropertyValue::MaskCorrespondencePoints(updated),
        )
    });
    let points = points.points();
    let mut rows = Vec::with_capacity(3 * points.len() + 1);
    let mut order = (0..points.len()).collect::<Vec<_>>();
    order.sort_unstable_by(|&a, &b| points[a].source.total_cmp(&points[b].source));
    for &index in &order {
        let pair = points[index];
        for (label, source) in [
            ("inspector-reshape-source-position", true),
            ("inspector-reshape-destination-position", false),
        ] {
            let coordinate = |pair: &MaskCorrespondencePoint| {
                if source {
                    pair.source
                } else {
                    pair.destination
                }
            };
            let current = coordinate(&pair);
            let (min, max) = points.iter().filter(|other| other.id != pair.id).fold(
                (0.0_f32, 1.0_f32.next_down()),
                |(min, max), other| {
                    let neighbor = coordinate(other);
                    if neighbor < current {
                        (min.max(neighbor.next_up()), max)
                    } else {
                        (min, max.min(neighbor.next_down()))
                    }
                },
            );
            let base = points.to_vec();
            let target = target.clone();
            let label = localizer.text(label);
            let mut input = NumberInput::new(current, min, max)
                .with_width(54.0)
                .with_decimals(3)
                .with_step(0.01)
                .enabled(can_edit)
                .on_change(move |value| {
                    let mut changed = base.clone();
                    if source {
                        changed[index].source = value;
                    } else {
                        changed[index].destination = value;
                    }
                    mask_correspondence_action(target.clone(), changed)
                });
            input.set_accessible_name(Some(label.clone()));
            rows.push(FlexChild::fixed(Box::new(
                FlexContainer::row(vec![
                    FlexChild::flex(Box::new(Label::new(label).muted()), 1.0),
                    FlexChild::flex(Box::new(input), 1.0),
                ])
                .with_gap(4.0),
            )));
        }

        let modes = [
            (
                MaskCorrespondenceInterpolation::Linear,
                "inspector-reshape-linear",
            ),
            (
                MaskCorrespondenceInterpolation::Smooth,
                "inspector-reshape-smooth",
            ),
        ];
        let selected = localizer.text(
            if pair.interpolation == MaskCorrespondenceInterpolation::Linear {
                modes[0].1
            } else {
                modes[1].1
            },
        );
        let items = modes
            .into_iter()
            .map(|(mode, label)| {
                let mut changed = points.to_vec();
                changed[index].interpolation = mode;
                MenuItem::new(localizer.text(label), action(changed))
                    .checked(mode == pair.interpolation)
            })
            .collect();
        let mut changed = points.to_vec();
        changed.remove(index);
        rows.push(FlexChild::fixed(Box::new(
            FlexContainer::row(vec![
                FlexChild::flex(
                    Box::new(Dropdown::new(selected, items).enabled(can_edit)),
                    1.0,
                ),
                FlexChild::fixed(Box::new(
                    Button::new(localizer.text("inspector-reshape-remove-pair"))
                        .enabled(can_edit)
                        .on_click(action(changed)),
                )),
            ])
            .with_gap(4.0),
        )));
    }

    rows.push(FlexChild::fixed(Box::new(
        Button::new(localizer.text("inspector-reshape-add-pair"))
            .enabled(can_edit && add.is_some())
            .on_click(add),
    )));
    Box::new(FlexContainer::column(rows).with_gap(4.0))
}

fn mask_correspondence_action(
    target: Option<InspectorPropertyTarget>,
    points: Vec<mondrian_core::MaskCorrespondencePoint>,
) -> Option<Action> {
    let points = mondrian_core::MaskCorrespondencePoints::new(points).ok()?;
    inspector_property_action(target, PropertyValue::MaskCorrespondencePoints(points))
}

fn qualifier_sample_editor(
    localizer: &Localizer,
    samples: &QualifierSampleSet,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
) -> Box<dyn Widget> {
    let mut rows = Vec::with_capacity(samples.samples().len() + 1);
    for (index, sample) in samples.samples().iter().copied().enumerate() {
        let base_for_color = samples.clone();
        let color_target = target.clone();
        let color = Color {
            r: sample.rgb[0],
            g: sample.rgb[1],
            b: sample.rgb[2],
            a: 1.0,
        };
        let color_picker = color_picker_trigger(color).enabled(can_edit).on_change(move |color| {
            let mut changed = base_for_color.samples().to_vec();
            changed[index].rgb = [
                color.r.clamp(0.0, 1.0),
                color.g.clamp(0.0, 1.0),
                color.b.clamp(0.0, 1.0),
            ];
            qualifier_sample_set_action(color_target.clone(), changed)
        });

        let operation_items = [
            (
                QualifierSampleOperation::Include,
                "inspector-qualifier-include",
            ),
            (
                QualifierSampleOperation::Exclude,
                "inspector-qualifier-exclude",
            ),
        ]
        .into_iter()
        .map(|(operation, message_id)| {
            let mut changed = samples.samples().to_vec();
            changed[index].operation = operation;
            MenuItem::new(
                localizer.text(message_id),
                qualifier_sample_set_action(target.clone(), changed),
            )
        })
        .collect();
        let operation_label = match sample.operation {
            QualifierSampleOperation::Include => "inspector-qualifier-include",
            QualifierSampleOperation::Exclude => "inspector-qualifier-exclude",
        };
        let mut without = samples.samples().to_vec();
        without.remove(index);
        let remove = qualifier_sample_set_action(target.clone(), without);
        rows.push(FlexChild::fixed(Box::new(
            FlexContainer::row(vec![
                FlexChild::fixed(Box::new(color_picker)),
                FlexChild::flex(
                    Box::new(
                        Dropdown::new(localizer.text(operation_label), operation_items)
                            .enabled(can_edit),
                    ),
                    1.0,
                ),
                FlexChild::fixed(Box::new(
                    Button::new(localizer.text("inspector-qualifier-remove-sample"))
                        .enabled(can_edit && remove.is_some())
                        .on_click(remove),
                )),
            ])
            .with_gap(4.0),
        )));
    }

    let can_add = can_edit && samples.samples().len() < MAX_QUALIFIER_SAMPLES;
    let add_action = |operation| {
        let mut changed = samples.samples().to_vec();
        changed.push(QualifierSample::new([0.5, 0.5, 0.5], operation));
        qualifier_sample_set_action(target.clone(), changed)
    };
    let add_include = add_action(QualifierSampleOperation::Include);
    let add_exclude = add_action(QualifierSampleOperation::Exclude);
    rows.push(FlexChild::fixed(Box::new(
        FlexContainer::row(vec![
            FlexChild::flex(
                Box::new(
                    Button::new(localizer.text("inspector-qualifier-add-include"))
                        .enabled(can_add && add_include.is_some())
                        .on_click(add_include),
                ),
                1.0,
            ),
            FlexChild::flex(
                Box::new(
                    Button::new(localizer.text("inspector-qualifier-add-exclude"))
                        .enabled(can_add && add_exclude.is_some())
                        .on_click(add_exclude),
                ),
                1.0,
            ),
        ])
        .with_gap(4.0),
    )));
    Box::new(FlexContainer::column(rows).with_gap(4.0))
}

pub(in crate::app_ui::panels) fn qualifier_sample_set_action(
    target: Option<InspectorPropertyTarget>,
    samples: Vec<QualifierSample>,
) -> Option<Action> {
    let samples = QualifierSampleSet::new(samples).ok()?;
    inspector_property_action(target, PropertyValue::QualifierSamples(samples))
}

fn inspector_choice_control_key(target: &InspectorPropertyTarget) -> Option<String> {
    let InspectorPropertyTarget::Effect { clip_id, effect_id, parameter } = target else {
        return None;
    };
    Some(format!(
        "inspector.choice.{clip_id}.{effect_id}.{}",
        parameter.animation_track_id
    ))
}

fn inspector_choice_menu(
    property: &InspectorEffectPropertyModel,
    value: &str,
    target: Option<&InspectorPropertyTarget>,
) -> (String, Vec<MenuItem>) {
    let text_choice = matches!(property.value, PropertyValue::Text(_));
    let mut choices: Vec<_> = if text_choice {
        property
            .enum_labels
            .iter()
            .map(|(key, label)| (key.as_str(), label.as_str(), None))
            .collect()
    } else if let Some(rows) = &property.presented_choices {
        rows.iter()
            .map(|option| {
                (
                    option.key.as_str(),
                    option.label.as_str(),
                    option.display_rank,
                )
            })
            .collect()
    } else {
        property
            .schema
            .enum_options
            .iter()
            .map(|option| {
                (
                    option.key.as_str(),
                    property.enum_labels.get(&option.key).unwrap_or(&option.display_name).as_str(),
                    option.display_rank,
                )
            })
            .collect()
    };
    choices.sort_by_key(|(_, _, rank)| rank.unwrap_or(0));
    let label = choices
        .iter()
        .find(|(key, _, _)| *key == value)
        .map_or_else(|| value.to_owned(), |(_, caption, _)| (*caption).to_owned());
    let items = choices
        .into_iter()
        .map(|(key, caption, _)| {
            let action = if text_choice {
                inspector_property_action(target.cloned(), PropertyValue::Text(key.to_owned()))
            } else if property.schema.enum_domain
                != mondrian_core::automation::ParameterEnumDomain::Declared
                && let Some(target @ InspectorPropertyTarget::Effect { .. }) = target
            {
                Some(
                    crate::app_ui::inspector_choice::InstanceChoiceSelection::action(
                        target.clone(),
                        key,
                        property.presented_choices.is_some(),
                    ),
                )
            } else {
                inspector_property_action(target.cloned(), PropertyValue::Enum(key.to_owned()))
            };
            MenuItem::new(caption, action).checked(key == value)
        })
        .collect();
    (label, items)
}

pub(crate) fn update_inspector_choice_widget(
    widget: &mut dyn Widget,
    property: &InspectorEffectPropertyModel,
    target: InspectorPropertyTarget,
) {
    let (Some(key), PropertyValue::Enum(value) | PropertyValue::Text(value)) =
        (inspector_choice_control_key(&target), &property.value)
    else {
        return;
    };

    fn update(
        widget: &mut dyn Widget,
        key: &str,
        property: &InspectorEffectPropertyModel,
        value: &str,
        target: &InspectorPropertyTarget,
    ) -> bool {
        if let Some(dropdown) = widget.as_any_mut().and_then(|any| any.downcast_mut::<Dropdown>())
            && dropdown.control_inspection_key() == Some(key)
        {
            let (label, items) = inspector_choice_menu(property, value, Some(target));
            dropdown.set_model(label, items);
            return true;
        }
        (0..widget.child_count()).any(|index| {
            widget
                .child_mut(index)
                .is_some_and(|child| update(child, key, property, value, target))
        })
    }

    update(widget, &key, property, value, &target);
}

pub(in crate::app_ui::panels) fn vector_property_widget(
    labels: &[&'static str],
    values: &[f64],
    property: &InspectorEffectPropertyModel,
    can_edit: bool,
    target: Option<InspectorPropertyTarget>,
) -> Box<dyn Widget> {
    let (type_min, type_max) = match property.value.value_type() {
        mondrian_core::PropertyValueType::IntVec2 | mondrian_core::PropertyValueType::IntVec3 => {
            (f64::from(i32::MIN), f64::from(i32::MAX))
        }
        mondrian_core::PropertyValueType::Vec2
        | mondrian_core::PropertyValueType::Vec3
        | mondrian_core::PropertyValueType::Vec4 => (-f64::from(f32::MAX), f64::from(f32::MAX)),
        _ => (-f64::MAX, f64::MAX),
    };
    let integer = matches!(
        property.value,
        PropertyValue::IntVec2(_) | PropertyValue::IntVec3(_)
    );
    let rows = labels
        .iter()
        .zip(values.iter())
        .enumerate()
        .map(|(component_index, (label, value))| {
            let numeric = property
                .schema
                .numeric
                .as_ref()
                .and_then(|contracts| contracts.get(component_index));
            let ((min, max), (hard_min, hard_max), step) = if let Some(numeric) = numeric {
                let hard = (
                    numeric.hard_range.min.max(type_min),
                    numeric.hard_range.max.min(type_max),
                );
                let soft = (
                    numeric.soft_range.min.clamp(hard.0, hard.1),
                    numeric.soft_range.max.clamp(hard.0, hard.1),
                );
                (soft, hard, numeric.step)
            } else {
                let (soft, hard) = parameter_double_ranges(property);
                let hard = (hard.0.max(type_min), hard.1.min(type_max));
                let soft = (soft.0.clamp(hard.0, hard.1), soft.1.clamp(hard.0, hard.1));
                (soft, hard, property.step)
            };
            let step = if integer {
                Some(step.unwrap_or(1.0).max(1.0))
            } else {
                step
            };
            let value = *value;
            let value = if value.is_finite() { value } else { hard_min }.clamp(hard_min, hard_max);

            let target = target.clone();
            let control = numeric_slider_input_control_with_hard_range(
                value,
                min,
                max,
                hard_min,
                hard_max,
                step.filter(|step| step.is_finite() && *step > 0.0),
                if integer {
                    0
                } else if matches!(
                    property.value,
                    PropertyValue::Vec2(_) | PropertyValue::Vec3(_) | PropertyValue::Vec4(_)
                ) {
                    numeric_decimals(step, value as f32)
                } else {
                    step.map_or(2, decimal_places_for_step)
                },
                can_edit,
                move |v: f64| {
                    inspector_property_channel_action(
                        target.clone(),
                        component_index,
                        v.clamp(hard_min, hard_max),
                    )
                },
            );
            FlexChild::fixed(Box::new(
                FlexContainer::row(vec![
                    FlexChild::fixed(Box::new(
                        Label::new(*label).muted().with_font_size(11.0).with_padding(0.0, 0.0),
                    )),
                    FlexChild::flex(control, 1.0),
                ])
                .with_gap(8.0),
            ))
        })
        .collect();
    Box::new(FlexContainer::column(rows).with_gap(4.0))
}

pub(super) fn parameter_float_ranges(
    property: &InspectorEffectPropertyModel,
) -> ((f64, f64), (f64, f64)) {
    let (soft, hard) = parameter_double_ranges(property);
    let hard = (
        hard.0.max(-f64::from(f32::MAX)),
        hard.1.min(f64::from(f32::MAX)),
    );
    (
        (soft.0.clamp(hard.0, hard.1), soft.1.clamp(hard.0, hard.1)),
        hard,
    )
}

fn parameter_double_ranges(property: &InspectorEffectPropertyModel) -> ((f64, f64), (f64, f64)) {
    let hard_min = property.hard_min.filter(|value| value.is_finite()).unwrap_or(-f64::MAX);
    let hard_max = property.hard_max.filter(|value| value.is_finite()).unwrap_or(f64::MAX);
    let (hard_min, hard_max) = (hard_min.min(hard_max), hard_min.max(hard_max));
    let min = property
        .min
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .clamp(hard_min, hard_max);
    let max = property
        .max
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(hard_min, hard_max);
    ((min.min(max), min.max(max)), (hard_min, hard_max))
}

pub(super) fn parameter_integer_ranges(
    property: &InspectorEffectPropertyModel,
) -> ((i64, i64), (i64, i64)) {
    let hard_min = property
        .hard_min
        .filter(|value| value.is_finite())
        .map_or(i64::MIN, |value| value.ceil() as i64);
    let hard_max = property
        .hard_max
        .filter(|value| value.is_finite())
        .map_or(i64::MAX, |value| value.floor() as i64);
    let (hard_min, hard_max) = (hard_min.min(hard_max), hard_min.max(hard_max));
    let min = property
        .min
        .filter(|value| value.is_finite())
        .map_or(0, |value| value.ceil() as i64)
        .clamp(hard_min, hard_max);
    let max = property
        .max
        .filter(|value| value.is_finite())
        .map_or(100, |value| value.floor() as i64)
        .clamp(hard_min, hard_max);
    ((min.min(max), min.max(max)), (hard_min, hard_max))
}

pub(in crate::app_ui::panels) fn numeric_decimals(
    descriptor_step: Option<f64>,
    value: f32,
) -> usize {
    if let Some(step) = descriptor_step.filter(|step| step.is_finite() && *step > 0.0) {
        return decimal_places_for_step(step);
    }
    if value.fract().abs() > f32::EPSILON {
        2
    } else {
        0
    }
}

pub(in crate::app_ui::panels) fn decimal_places_for_step(step: f64) -> usize {
    let mut scaled = step.abs();
    for decimals in 0..=4 {
        if (scaled.round() - scaled).abs() < 1.0e-6 {
            return decimals;
        }
        scaled *= 10.0;
    }
    4
}

#[cfg(test)]
pub(in crate::app_ui::panels) fn inspector_effect_property_action(
    selection: Option<SelectedClipRef>,
    effect_id: EffectId,
    parameter: AnimationParameterAddress,
    value: PropertyValue,
) -> Option<Action> {
    inspector_property_action(
        selection.map(|selection| InspectorPropertyTarget::Effect {
            clip_id: selection.clip_id,
            effect_id,
            parameter,
        }),
        value,
    )
}

pub(in crate::app_ui::panels) fn inspector_property_action(
    target: Option<InspectorPropertyTarget>,
    value: PropertyValue,
) -> Option<Action> {
    inspector_property_write_action(target, |parameter| ParameterValueWrite::Value {
        parameter,
        value,
    })
}

pub(super) fn inspector_property_channel_action(
    target: Option<InspectorPropertyTarget>,
    index: usize,
    value: f64,
) -> Option<Action> {
    inspector_property_write_action(target, |parameter| ParameterValueWrite::Channels {
        parameter,
        channel_values: vec![(index, value)],
    })
}

pub(super) fn inspector_property_write_action(
    target: Option<InspectorPropertyTarget>,
    write: impl FnOnce(AnimationParameterAddress) -> ParameterValueWrite,
) -> Option<Action> {
    Some(target?.write_action(write))
}
