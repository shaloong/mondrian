//! Inspector navigation is view state. Point edits target the existing author parameter.

use mondrian_core::automation::{
    ParameterNumericRange, ParameterValueWrite, ParametricCurves, ParametricPoint,
    ParametricPointEdit, PropertyValue,
};
use mondrian_editor_state::Action;
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{
    Button, CurveEdit, CurveEditor, CurveGestureEvent, CurvePoint, CurvePointTarget, CurvePreview,
    CurveValueAxis, Dropdown, FlexChild, FlexContainer, Label, MenuItem, NumberInput,
};
use serde::{Deserialize, Serialize};

use super::InspectorEffectPropertyModel;
use crate::app::ui_actions::APP_SHELL_NAMESPACE;
use crate::app_ui::{localization::Localizer, resource_dialog::InspectorPropertyTarget};

pub(in crate::app_ui) const SELECT_POINT: &str = "select-parametric-point";
const GRAPH_KEY_PREFIX: &str = "parametric:";

#[derive(Serialize, Deserialize)]
pub(in crate::app_ui) struct GraphKey {
    pub target: InspectorPropertyTarget,
    pub background: Option<String>,
    pub input: [f64; 2],
    output: [f64; 2],
    selection: PointSelection,
}

impl GraphKey {
    pub(in crate::app_ui) fn from_curve(curve: &CurveEditor) -> Option<Self> {
        serde_json::from_str(curve.view_key()?.strip_prefix(GRAPH_KEY_PREFIX)?).ok()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::app_ui) struct PointSelection {
    pub channel: usize,
    pub point: usize,
}

impl PointSelection {
    pub(in crate::app_ui) fn bounded(self, curves: &ParametricCurves) -> Self {
        let channel = self.channel.min(curves.channels().len() - 1);
        let point = self.point.min(curves.channels()[channel].len().saturating_sub(1));
        Self { channel, point }
    }
}

#[derive(Serialize, Deserialize)]
pub(in crate::app_ui) struct SelectPoint {
    pub target: InspectorPropertyTarget,
    pub selection: PointSelection,
}

impl SelectPoint {
    fn action(self) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.to_owned(),
            name: SELECT_POINT.to_owned(),
            payload: serde_json::to_value(self).expect("parametric selection is serializable"),
        }
    }
}

pub(super) fn retain_selection(
    current: &mut [InspectorEffectPropertyModel],
    previous: &[InspectorEffectPropertyModel],
) {
    for property in current {
        let PropertyValue::ParametricCurves(curves) = &property.value else {
            continue;
        };
        let Some(prior) = previous.iter().find(|prior| prior.address == property.address) else {
            continue;
        };
        let mut selection = prior.parametric_selection.bounded(curves);
        if let PropertyValue::ParametricCurves(before) = &prior.value
            && let Some(point) = before
                .channels()
                .get(selection.channel)
                .and_then(|points| points.get(prior.parametric_selection.point))
        {
            let points = &curves.channels()[selection.channel];
            let index = points.partition_point(|candidate| candidate.x < point.x);
            if points.get(index).is_some_and(|current| current.x == point.x) {
                selection.point = index;
            }
        }
        property.parametric_selection = selection;
    }
}

pub(super) fn editor(
    localizer: &Localizer,
    curves: &ParametricCurves,
    channel_labels: &[String],
    background: Option<&str>,
    selection: PointSelection,
    target: Option<InspectorPropertyTarget>,
    can_edit: bool,
) -> Box<dyn Widget> {
    let selection = selection.bounded(curves);
    let navigate =
        |selection| target.clone().map(|target| SelectPoint { target, selection }.action());
    let channel_label = |channel: usize| {
        channel_labels
            .get(channel)
            .filter(|label| !label.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                localizer.format_text("parametric-channel", "number", &(channel + 1).to_string())
            })
    };
    let channels = (0..curves.channels().len())
        .map(|channel| {
            let action = navigate(PointSelection { channel, point: 0 });
            MenuItem::new(channel_label(channel), action).checked(channel == selection.channel)
        })
        .collect();
    let points = &curves.channels()[selection.channel];
    let point = points.get(selection.point).copied();
    let navigation_target = target.clone();
    let mut point_number =
        NumberInput::new(selection.point as i64 + 1, 1, points.len().max(1) as i64)
            .with_width(50.0)
            .enabled(target.is_some() && points.len() > 1)
            .on_change(move |index| {
                navigation_target.clone().map(|target| {
                    SelectPoint {
                        target,
                        selection: PointSelection { point: (index - 1) as usize, ..selection },
                    }
                    .action()
                })
            });
    point_number.set_accessible_name(Some(localizer.text("parametric-point")));
    let remove = point.and_then(|point| {
        write(
            target.as_ref(),
            selection.channel,
            ParametricPointEdit::Remove { point },
        )
    });
    let add = can_edit
        .then(|| insertion(curves, selection.channel))
        .flatten()
        .and_then(|point| {
            write(
                target.as_ref(),
                selection.channel,
                ParametricPointEdit::Insert { point },
            )
        });
    let number_widget = |is_input: bool, label: &str| {
        let label = localizer.text(label);
        let target = target.clone();
        let value = point.map_or(0.0, |point| if is_input { point.x } else { point.y });
        let mut input = NumberInput::new(value, -f64::MAX, f64::MAX)
            .with_width(65.0)
            .enabled(can_edit && point.is_some())
            .on_change(move |value| {
                let from = point?;
                let to = if is_input {
                    ParametricPoint { x: value, ..from }
                } else {
                    ParametricPoint { y: value, ..from }
                };
                write(
                    target.as_ref(),
                    selection.channel,
                    ParametricPointEdit::Move { from, to },
                )
            });
        input.set_accessible_name(Some(label.clone()));
        FlexChild::flex(
            Box::new(
                FlexContainer::row(vec![
                    FlexChild::fixed(Box::new(Label::new(label))),
                    FlexChild::flex(Box::new(input), 1.0),
                ])
                .with_gap(4.0),
            ),
            1.0,
        )
    };
    let point_selector: Box<dyn Widget> = if points.is_empty() {
        Box::new(Label::new(localizer.text("parametric-empty")).muted())
    } else {
        Box::new(
            FlexContainer::row(vec![
                FlexChild::fixed(Box::new(Label::new(localizer.text("parametric-point")))),
                FlexChild::fixed(Box::new(point_number)),
                FlexChild::fixed(Box::new(Label::new(format!("/ {}", points.len())))),
            ])
            .with_gap(4.0),
        )
    };
    Box::new(
        FlexContainer::column(vec![
            FlexChild::fixed(Box::new(
                Dropdown::new(channel_label(selection.channel), channels)
                    .with_max_visible_items(8)
                    .enabled(target.is_some() && curves.channels().len() > 1),
            )),
            FlexChild::fixed(point_selector),
            FlexChild::fixed(Box::new(
                FlexContainer::row(vec![
                    number_widget(true, "parametric-input"),
                    number_widget(false, "parametric-output"),
                ])
                .with_gap(4.0),
            )),
            FlexChild::fixed(Box::new(
                FlexContainer::row(vec![
                    FlexChild::flex(
                        Box::new(
                            Button::new(localizer.text("parametric-add-point"))
                                .enabled(add.is_some())
                                .on_click(add),
                        ),
                        1.0,
                    ),
                    FlexChild::flex(
                        Box::new(
                            Button::new(localizer.text("parametric-remove-point"))
                                .enabled(can_edit && remove.is_some())
                                .on_click(remove),
                        ),
                        1.0,
                    ),
                ])
                .with_gap(4.0),
            )),
            FlexChild::fixed(Box::new(graph(
                localizer, curves, selection, target, can_edit, background,
            ))),
        ])
        .with_gap(4.0),
    )
}

fn graph(
    localizer: &Localizer,
    curves: &ParametricCurves,
    selection: PointSelection,
    target: Option<InspectorPropertyTarget>,
    can_edit: bool,
    background: Option<&str>,
) -> CurveEditor {
    let channel = selection.channel;
    let points = &curves.channels()[channel];
    let [min, max] = curves.domain();
    let input = ParameterNumericRange {
        min: points.first().map_or(min, |point| min.min(point.x)),
        max: points.last().map_or(max, |point| max.max(point.x)),
    };
    let display = samples(curves, channel, input);
    let output = output_range(&display);
    let axis = CurveValueAxis::new(
        output,
        ParameterNumericRange { min: -f64::MAX, max: f64::MAX },
        None,
    )
    .expect("validated parametric curve defines finite graph bounds");
    let unselected_points = curves.channels().iter().map(Vec::len).sum::<usize>() - points.len();
    let mut graph = CurveEditor::with_unanchored_points(
        points.iter().map(|point| project(input, *point)).collect(),
        axis,
    )
    .with_display_points(display)
    .with_view_key(target.as_ref().and_then(|target| {
        let key = GraphKey {
            target: target.clone(),
            background: background.map(String::from),
            input: [input.min, input.max],
            output: [output.min, output.max],
            selection,
        };
        serde_json::to_string(&key).ok().map(|key| format!("{GRAPH_KEY_PREFIX}{key}"))
    }))
    .with_point_insertion_limit(
        crate::openfx_host::MAX_PARAMETRIC_CONTROL_POINTS.saturating_sub(unselected_points),
    )
    .enabled(can_edit && target.is_some());
    graph.set_accessible_name(Some(localizer.text("parametric-curve")));
    graph.select((!points.is_empty()).then_some(selection.point));

    let draft = curves.clone();
    let original = curves.clone();
    graph
        .with_preview_projection(move |event| {
            let CurveGestureEvent::Edit { edit, .. } = event else {
                return None;
            };
            let edit = point_edit(input, &draft.channels()[channel], edit)?;
            let curve = draft.edit_point(channel, edit).ok()?;
            Some(CurvePreview {
                display_points: samples(&curve, channel, input),
                tangents: Vec::new(),
                key_points: Vec::new(),
                virtual_boundaries: [None, None],
            })
        })
        .on_edit(move |edit| {
            write(
                target.as_ref(),
                channel,
                point_edit(input, &original.channels()[channel], edit)?,
            )
        })
}

fn output_range(points: &[CurvePoint]) -> ParameterNumericRange {
    let Some(first) = points.first() else {
        return ParameterNumericRange { min: 0.0, max: 1.0 };
    };
    let range = points.iter().skip(1).fold(
        ParameterNumericRange { min: first.y, max: first.y },
        |range, point| ParameterNumericRange {
            min: range.min.min(point.y),
            max: range.max.max(point.y),
        },
    );
    if range.min < range.max {
        range
    } else {
        let padding = range.min.abs().max(1.0) * 0.5;
        ParameterNumericRange {
            min: (range.min - padding).max(-f64::MAX),
            max: (range.max + padding).min(f64::MAX),
        }
    }
}

fn project(input: ParameterNumericRange, point: ParametricPoint) -> CurvePoint {
    let x = input.normalized_position(point.x).expect("finite parametric graph coordinate");
    CurvePoint { x: x as f32, y: point.y }
}

fn samples(
    curves: &ParametricCurves,
    channel: usize,
    input: ParameterNumericRange,
) -> Vec<CurvePoint> {
    const INTERVALS: u32 = 128;
    let mut points: Vec<_> = (0..=INTERVALS)
        .filter_map(|i| {
            let x = input.value_at_normalized_position(f64::from(i) / f64::from(INTERVALS))?;
            let y = curves.evaluate(channel, x)?;
            Some(ParametricPoint { x, y })
        })
        .chain(curves.channels()[channel].iter().copied())
        .collect();
    points.sort_by(|a, b| a.x.total_cmp(&b.x));
    points.into_iter().map(|point| project(input, point)).collect()
}

fn point_edit(
    input: ParameterNumericRange,
    points: &[ParametricPoint],
    edit: CurveEdit,
) -> Option<ParametricPointEdit> {
    let input_at = |point: CurvePoint| input.value_at_normalized_position(f64::from(point.x));
    match edit {
        CurveEdit::Insert { point, .. } => Some(ParametricPointEdit::Insert {
            point: ParametricPoint { x: input_at(point)?, y: point.y },
        }),
        CurveEdit::Move { target: CurvePointTarget::Snapshot(index), point } => {
            let from = *points.get(index)?;
            // A vertical drag must keep the exact knot X even when multiple
            // authored knots share a single projected coordinate.
            let x = if project(input, from).x == point.x {
                from.x
            } else {
                input_at(point)?
            };
            Some(ParametricPointEdit::Move { from, to: ParametricPoint { x, y: point.y } })
        }
        CurveEdit::Delete { target: CurvePointTarget::Snapshot(index) } => {
            Some(ParametricPointEdit::Remove { point: *points.get(index)? })
        }
        _ => None,
    }
}

fn write(
    target: Option<&InspectorPropertyTarget>,
    channel: usize,
    edit: ParametricPointEdit,
) -> Option<Action> {
    Some(
        target?.write_action(|parameter| ParameterValueWrite::ParametricPoint {
            parameter,
            channel,
            edit,
        }),
    )
}

fn insertion(curves: &ParametricCurves, channel: usize) -> Option<ParametricPoint> {
    if curves.channels().iter().map(Vec::len).sum::<usize>()
        >= crate::openfx_host::MAX_PARAMETRIC_CONTROL_POINTS
    {
        return None;
    }
    let points = &curves.channels()[channel];
    let [min, max] = curves.domain();
    let mut previous = min;
    let mut gap = (min, min);
    for right in points
        .iter()
        .map(|point| point.x)
        .filter(|x| min < *x && *x < max)
        .chain(std::iter::once(max))
    {
        let middle = previous.midpoint(right);
        if previous < middle && middle < right && right - previous > gap.1 - gap.0 {
            gap = (previous, right);
        }
        previous = right;
    }
    let above = points.last().map_or(max, |point| point.x.next_up());
    let below = points.first().map_or(min, |point| point.x.next_down());
    [gap.0.midpoint(gap.1), min, max, above, below].into_iter().find_map(|x| {
        let index = points.partition_point(|point| point.x < x);
        if points.get(index).is_some_and(|point| point.x == x) {
            return None;
        }
        Some(ParametricPoint { x, y: curves.evaluate(channel, x)? })
    })
}
