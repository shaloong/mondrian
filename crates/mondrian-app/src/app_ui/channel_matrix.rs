//! CMT-13 Color Matrix table editor.
//!
//! The editor is an app-layer view over the existing twelve `Float` weights of
//! `builtin.channel_mixer`. It owns no second matrix representation: each of
//! the twelve inputs maps to one existing weight parameter and dispatches the
//! same single-channel authoring write as the scalar Inspector rows. The
//! existing Monochrome and Invert Matrix rows remain the sole controls for
//! those semantics, and the inverse is still resolved only when the effect
//! graph is built.

use mondrian_core::automation::AnimationParameterAddress;
use mondrian_core::types::EffectId;
use mondrian_ui_core::types::{LayoutConstraint, Point, Rect, Size, WidgetId};
use mondrian_ui_core::widget::{
    AccessibilityNode, AccessibilityRole, AccessibilityState, EventContext, PaintContext,
};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::{Label, NumberInput};

use crate::app::product_action::{ParameterValueWrite, VisualEffectSetParameterValuePayload};
use crate::app::ui_actions::visual_effect_set_parameter_value_action;
use crate::app::SelectedClipRef;

use super::localization::Localizer;

/// One evaluated Channel Mixer weight shown as a matrix cell.
#[derive(Debug, Clone)]
pub(crate) struct InspectorChannelMatrixCell {
    /// Stable owner-local parameter instance used by the single-cell write.
    pub(crate) address: AnimationParameterAddress,
    /// Evaluated authored percentage at the same author time as scalar rows.
    pub(crate) value: f32,
    /// Inclusive hard minimum from the descriptor schema.
    pub(crate) hard_min: f64,
    /// Inclusive hard maximum from the descriptor schema.
    pub(crate) hard_max: f64,
    /// Authored step from the descriptor schema.
    pub(crate) step: Option<f64>,
    /// Minimum displayed decimals, matching the scalar row convention.
    pub(crate) decimals: usize,
}

/// Complete 3×4 Color Matrix projection for one Channel Mixer effect.
#[derive(Debug, Clone)]
pub(crate) struct InspectorChannelMatrixModel {
    /// Twelve weights in row-major order: outputs red, green, blue × inputs
    /// red, green, blue, offset.
    pub(crate) cells: [InspectorChannelMatrixCell; 12],
    /// Whether at least one weight differs from its identity default or is
    /// animated, so resetting would execute an authoring change.
    pub(crate) can_reset_identity: bool,
}

const TITLE_HEIGHT: f32 = 16.0;
const TITLE_GAP: f32 = 4.0;
const COLUMN_HEADER_HEIGHT: f32 = 14.0;
const HEADER_GAP: f32 = 4.0;
const ROW_HEIGHT: f32 = 28.0;
const ROW_GAP: f32 = 4.0;
const COLUMN_GAP: f32 = 4.0;
const CELL_TARGET_WIDTH: f32 = 44.0;
const ROW_HEADER_MIN_WIDTH: f32 = 34.0;
const ROW_HEADER_MAX_WIDTH: f32 = 84.0;
const ROW_HEADER_TEXT_PADDING: f32 = 6.0;
const HEADER_FONT_SIZE: f32 = 11.0;

/// Fixed editor height: title, column header, and three 28px data rows.
pub(crate) const CHANNEL_MATRIX_EDITOR_HEIGHT: f32 =
    TITLE_HEIGHT + TITLE_GAP + COLUMN_HEADER_HEIGHT + HEADER_GAP + 3.0 * ROW_HEIGHT + 2.0 * ROW_GAP;

/// App-layer widget composing plain [`Label`]s and twelve [`NumberInput`]s.
///
/// `child_count` exposes only the twelve numeric inputs in row-major order, so
/// Tab traversal, focus inspection, and accessibility parent assignment follow
/// the matrix reading order. Title, row, and column labels are painted by this
/// widget and are not focusable children.
pub(crate) struct ChannelMatrixEditor {
    id: WidgetId,
    bounds: Rect,
    title: Label,
    column_headers: [Label; 4],
    row_headers: [Label; 3],
    compact_row_headers: [Label; 3],
    compact: bool,
    inputs: [NumberInput<f64>; 12],
    preferred_row_header_width: f32,
    title_text: String,
    can_edit: bool,
}

impl ChannelMatrixEditor {
    pub(crate) fn new(
        localizer: &Localizer,
        matrix: &InspectorChannelMatrixModel,
        can_edit: bool,
        selection: Option<SelectedClipRef>,
        effect_id: EffectId,
    ) -> Self {
        let title_text = localizer.text("inspector-channel-matrix-title");
        let column_texts = [
            localizer.text("inspector-channel-matrix-column-red"),
            localizer.text("inspector-channel-matrix-column-green"),
            localizer.text("inspector-channel-matrix-column-blue"),
            localizer.text("inspector-channel-matrix-column-offset"),
        ];
        let row_texts = [
            localizer.text("inspector-channel-matrix-row-red"),
            localizer.text("inspector-channel-matrix-row-green"),
            localizer.text("inspector-channel-matrix-row-blue"),
        ];
        let header_label = |text: &str| {
            Label::new(text.to_owned())
                .muted()
                .with_font_size(HEADER_FONT_SIZE)
                .with_padding(0.0, 0.0)
        };
        let column_headers = column_texts.clone().map(|text| header_label(&text));
        let row_headers = row_texts.clone().map(|text| header_label(&text));
        // The first three input and output channels share localized color names.
        // The accessible name below always includes the full output label.
        let compact_row_headers = std::array::from_fn(|i| header_label(&column_texts[i]));
        let preferred_row_header_width = row_headers
            .iter()
            .map(|label| {
                label
                    .measure(LayoutConstraint {
                        min: Size::ZERO,
                        max: Size::new(f32::MAX, f32::MAX),
                    })
                    .width
            })
            .fold(0.0_f32, f32::max)
            + ROW_HEADER_TEXT_PADDING;
        let inputs: [NumberInput<f64>; 12] = std::array::from_fn(|index| {
            let cell = &matrix.cells[index];
            let row_label = &row_texts[index / 4];
            let column_label = &column_texts[index % 4];
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("row", row_label.as_str());
            args.set("column", column_label.as_str());
            let accessible_name =
                localizer.format("inspector-channel-matrix-cell-name", Some(&args));
            let address = cell.address.clone();
            let mut input = NumberInput::new(f64::from(cell.value), cell.hard_min, cell.hard_max)
                .with_width(48.0)
                .with_step(cell.step.unwrap_or(1.0))
                .with_decimals(cell.decimals)
                .enabled(can_edit)
                .on_change(move |value: f64| {
                    let selection = selection.filter(|_| can_edit)?;
                    Some(visual_effect_set_parameter_value_action(
                        VisualEffectSetParameterValuePayload {
                            clip_id: selection.clip_id,
                            effect_id,
                            write: ParameterValueWrite::Channels {
                                parameter: address.clone(),
                                channel_values: vec![(0, value)],
                            },
                        },
                    ))
                });
            input.set_accessible_name(Some(accessible_name));
            input.set_control_inspection_key(Some(format!(
                "inspector-channel-matrix:{effect_id}:{index}"
            )));
            input
        });
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            title: header_label(&title_text),
            column_headers,
            row_headers,
            compact_row_headers,
            compact: false,
            inputs,
            preferred_row_header_width,
            title_text,
            can_edit,
        }
    }

    /// Row-header lane width, inter-column gap, and equal column width for
    /// `width`. Columns never extend past the editor's visible width.
    fn column_metrics(width: f32, preferred_header: f32) -> (f32, f32, f32) {
        let width = width.max(0.0);
        let gap = COLUMN_GAP.min(width / 8.0);
        let available = width - 3.0 * gap;
        // Allow the header to grow only after reserving four usable fields.
        // Below the minimum layout width, shrink all five lanes together.
        let minimum = ROW_HEADER_MIN_WIDTH.min(available / 5.0);
        let header_budget = (available - 4.0 * CELL_TARGET_WIDTH).max(minimum);
        let row_header_width =
            preferred_header.clamp(minimum, ROW_HEADER_MAX_WIDTH).min(header_budget);
        let column_width = (available - row_header_width) / 4.0;
        (row_header_width, gap, column_width)
    }

    fn column_x(x: f32, row_header_width: f32, gap: f32, column_width: f32, column: usize) -> f32 {
        x + row_header_width + column as f32 * (column_width + gap)
    }
}

fn event_pointer_position(event: &UiEvent) -> Option<Point> {
    match event {
        UiEvent::MouseDown { position, .. }
        | UiEvent::MouseUp { position, .. }
        | UiEvent::MouseMove { position, .. }
        | UiEvent::MouseWheel { position, .. }
        | UiEvent::DragEnter { position, .. }
        | UiEvent::DragOver { position, .. }
        | UiEvent::Drop { position, .. } => Some(*position),
        _ => None,
    }
}

impl Widget for ChannelMatrixEditor {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let preferred_width = if constraint.max.width.is_finite() {
            constraint.max.width
        } else {
            300.0
        };
        constraint.constrain(Size::new(preferred_width, CHANNEL_MATRIX_EDITOR_HEIGHT))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let width = bounds.width.max(0.0);
        let (row_header_width, gap, column_width) =
            Self::column_metrics(width, self.preferred_row_header_width);
        self.compact = row_header_width < self.preferred_row_header_width;
        let mut y = bounds.y;
        self.title.layout(Rect::new(bounds.x, y, width, TITLE_HEIGHT));
        y += TITLE_HEIGHT + TITLE_GAP;
        for (column, header) in self.column_headers.iter_mut().enumerate() {
            let column_x = Self::column_x(bounds.x, row_header_width, gap, column_width, column);
            let measured = header.measure(LayoutConstraint {
                min: Size::ZERO,
                max: Size::new(column_width.max(0.0), COLUMN_HEADER_HEIGHT),
            });
            let header_width = measured.width.min(column_width).max(0.0);
            header.layout(Rect::new(
                column_x + (column_width - header_width).max(0.0) * 0.5,
                y,
                header_width,
                COLUMN_HEADER_HEIGHT,
            ));
        }
        y += COLUMN_HEADER_HEIGHT + HEADER_GAP;
        let headers = if self.compact {
            &mut self.compact_row_headers
        } else {
            &mut self.row_headers
        };
        for (row, header) in headers.iter_mut().enumerate() {
            let row_y = y + row as f32 * (ROW_HEIGHT + ROW_GAP);
            let measured = header.measure(LayoutConstraint {
                min: Size::ZERO,
                max: Size::new(row_header_width.max(0.0), ROW_HEIGHT),
            });
            let label_height = measured.height.min(ROW_HEIGHT);
            header.layout(Rect::new(
                bounds.x,
                row_y + (ROW_HEIGHT - label_height).max(0.0) * 0.5,
                (row_header_width - ROW_HEADER_TEXT_PADDING).max(0.0).min(measured.width),
                label_height,
            ));
            for column in 0..4 {
                let column_x =
                    Self::column_x(bounds.x, row_header_width, gap, column_width, column);
                self.inputs[row * 4 + column].layout(Rect::new(
                    column_x,
                    row_y,
                    column_width,
                    ROW_HEIGHT,
                ));
            }
        }
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let Some(position) = event_pointer_position(event) {
            let hit = (0..self.inputs.len())
                .rev()
                .find(|index| self.inputs[*index].hit_test(position));
            return match hit {
                Some(index) => self.inputs[index].event(event, ctx),
                None => EventResult::Ignored,
            };
        }
        if let Some(focused) = ctx.focus.focused_widget()
            && let Some(index) = self.inputs.iter().position(|input| input.id() == focused)
        {
            return self.inputs[index].event(event, ctx);
        }
        for input in &mut self.inputs {
            if input.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        ctx.push_clip(self.bounds);
        self.title.paint(ctx);
        for header in &self.column_headers {
            header.paint(ctx);
        }
        let headers = if self.compact {
            &self.compact_row_headers
        } else {
            &self.row_headers
        };
        for header in headers {
            header.paint(ctx);
        }
        for input in &self.inputs {
            input.paint(ctx);
        }
        ctx.pop_clip();
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point) || self.inputs.iter().any(|input| input.hit_test(point))
    }

    fn child_count(&self) -> usize {
        self.inputs.len()
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.inputs.get(index).map(|input| input as &dyn Widget)
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        self.inputs.get_mut(index).map(|input| input as &mut dyn Widget)
    }

    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(self.id, AccessibilityRole::Group)
                .with_name(self.title_text.clone())
                .with_state(AccessibilityState {
                    disabled: !self.can_edit,
                    ..AccessibilityState::default()
                }),
        )
    }

    fn accessibility_bounds(&self) -> Option<Rect> {
        Some(self.bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_output_labels_leave_room_for_all_four_matrix_inputs() {
        for (width, expected) in [(248.0, 44.0), (308.0, 53.0)] {
            let (header, gap, cell) = ChannelMatrixEditor::column_metrics(width, 90.0);
            assert_eq!(cell, expected);
            assert_eq!(header + 3.0 * gap + 4.0 * cell, width);
        }
        for width in 0..=320 {
            let width = width as f32;
            let (header, gap, cell) = ChannelMatrixEditor::column_metrics(width, 79.09);
            assert!(header >= 0.0 && gap >= 0.0 && cell >= 0.0);
            assert!((header + 3.0 * gap + 4.0 * cell - width).abs() < 0.001);
            if width >= 206.0 {
                assert!(cell >= 40.0);
            }
        }
    }
}
