//! Property panel containers for inspector-style UI.
//!
//! This module provides a small reusable layout for labeled editor controls:
//! title, optional subtitle, sections, and rows with a label plus one widget.

use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_theme::{Theme, ThemePreset};

use crate::paint::color_with_alpha;
use crate::{FormLayout, FormRowOptions, Label, VectorIcon};
use mondrian_editor_state::Action;

#[derive(Debug, Clone, Copy, PartialEq)]
struct PropertyPanelVisualTokens {
    options: PropertyPanelOptions,
    panel_radius: f32,
    title_font_size: f32,
    subtitle_font_size: f32,
    row_label_font_size: f32,
    section_title_font_size: f32,
    empty_title_font_size: f32,
    empty_description_font_size: f32,
    header_title_y_offset: f32,
    header_title_height: f32,
    header_subtitle_y_offset: f32,
    header_subtitle_height: f32,
    header_with_subtitle_height: f32,
    header_without_subtitle_height: f32,
    preferred_width: f32,
    empty_state_height: f32,
    empty_max_width: f32,
    empty_icon_size: f32,
    empty_icon_text_gap: f32,
    empty_description_gap: f32,
    empty_icon_alpha: f32,
    section_header_height: f32,
    section_header_title_y_offset: f32,
    section_header_title_height: f32,
    section_bounds_inset_x: f32,
    section_divider_height: f32,
    section_divider_alpha: f32,
    section_selected_alpha: f32,
    section_selected_radius: f32,
}

impl PropertyPanelVisualTokens {
    fn from_theme(theme: &Theme) -> Self {
        let spacing = &theme.spacing;
        let typography = &theme.typography;
        Self {
            options: PropertyPanelOptions::from_theme(theme),
            panel_radius: spacing.radius_none,
            title_font_size: (typography.small.font_size + typography.body.font_size) * 0.5,
            subtitle_font_size: typography.metadata.font_size,
            row_label_font_size: typography.small.font_size,
            section_title_font_size: typography.body.font_size,
            empty_title_font_size: typography.body.font_size,
            empty_description_font_size: typography.small.font_size,
            header_title_y_offset: spacing.panel_inner_margin.1,
            header_title_height: (typography.small.line_height + spacing.border_emphasis).max(1.0),
            header_subtitle_y_offset: spacing.property_row_height,
            header_subtitle_height: typography.small.line_height.max(1.0),
            header_with_subtitle_height: (spacing.property_row_height + spacing.md).max(1.0),
            header_without_subtitle_height: typography.large.line_height.max(1.0),
            preferred_width: spacing.tooltip_max_width.max(1.0),
            empty_state_height: (spacing.property_row_height * 3.0
                + spacing.md
                + spacing.border_emphasis)
                .max(1.0),
            empty_max_width: (spacing.tooltip_max_width
                - spacing.xl
                - spacing.md
                - spacing.border_emphasis)
                .max(1.0),
            empty_icon_size: spacing.interact_height.max(1.0),
            empty_icon_text_gap: spacing.md,
            empty_description_gap: spacing.sm.max(0.0),
            empty_icon_alpha: 0.80,
            section_header_height: (typography.body.line_height + spacing.sm * 2.0).max(1.0),
            section_header_title_y_offset: spacing.sm,
            section_header_title_height: typography.body.line_height.max(1.0),
            section_bounds_inset_x: spacing.sm,
            section_divider_height: spacing.border_standard.max(0.0),
            section_divider_alpha: 0.82,
            section_selected_alpha: 0.10,
            section_selected_radius: spacing.radius_sm,
        }
    }
}

impl Default for PropertyPanelVisualTokens {
    fn default() -> Self {
        Self::from_theme(&mondrian_ui_theme::current_theme())
    }
}

/// Layout options for [`PropertyPanel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PropertyPanelOptions {
    /// Outer padding around panel content.
    pub margin: f32,
    /// Width reserved for row labels.
    pub label_width: f32,
    /// Default row height.
    pub row_height: f32,
    /// Gap between label and control.
    pub control_gap: f32,
    /// Gap between sections.
    pub section_gap: f32,
}

impl PropertyPanelOptions {
    /// Create layout options from theme spacing tokens.
    pub fn from_theme(theme: &Theme) -> Self {
        let spacing = &theme.spacing;
        Self {
            margin: spacing.panel_inner_margin.0,
            label_width: spacing.property_row_height * 3.0,
            row_height: spacing.property_row_height + spacing.border_emphasis,
            control_gap: spacing.md,
            section_gap: spacing.sm,
        }
    }

    fn form_row_options(&self) -> FormRowOptions {
        FormRowOptions {
            label_width: self.label_width,
            control_gap: self.control_gap,
            ..FormRowOptions::default()
        }
    }
}

impl Default for PropertyPanelOptions {
    fn default() -> Self {
        Self::from_theme(&ThemePreset::Dark.build())
    }
}

enum PropertyRowHeight {
    Default,
    Fixed(f32),
    Remaining(f32),
    Content,
}

/// One labeled control row in a [`PropertySection`].
pub struct PropertyRow {
    key: Option<String>,
    label: Label,
    control: Box<dyn Widget>,
    full_width: bool,
    tooltip: Option<String>,
    tooltip_visible: bool,
    height: PropertyRowHeight,
    bounds: Rect,
    control_bounds: Rect,
    label_position: Point,
    label_indent: f32,
    label_width: Option<f32>,
}

impl PropertyRow {
    /// Create a property row from a label and an owned control widget.
    pub fn new(label: impl Into<String>, control: Box<dyn Widget>) -> Self {
        let visual = PropertyPanelVisualTokens::default();
        Self {
            key: None,
            label: Label::new(label.into())
                .muted()
                .with_font_size(visual.row_label_font_size)
                .with_padding(0.0, 0.0),
            control,
            full_width: false,
            tooltip: None,
            tooltip_visible: false,
            height: PropertyRowHeight::Default,
            bounds: Rect::ZERO,
            control_bounds: Rect::ZERO,
            label_position: Point::ZERO,
            label_indent: 0.0,
            label_width: None,
        }
    }

    /// Full-width rows skip the label lane while preserving standard row
    /// spacing, clipping, tooltip, and content-height behavior.
    pub fn full_width(control: Box<dyn Widget>) -> Self {
        let mut row = Self::new("", control);
        row.full_width = true;
        row
    }

    /// Indent a nested row label while keeping the control column aligned.
    pub fn with_label_indent(mut self, pixels: f32) -> Self {
        self.label_indent = pixels.max(0.0);
        self
    }

    /// Override the shared form label lane for a compact or compound row.
    /// A zero-width label uses the entire content lane.
    pub fn with_label_width(mut self, width: f32) -> Self {
        self.label_width = Some(width.max(0.0));
        self
    }

    fn form_layout(
        &self,
        base: FormRowOptions,
        bounds: Rect,
        min_control: f32,
    ) -> (FormLayout, f32) {
        let width = if self.full_width {
            0.0
        } else {
            self.label_width.unwrap_or(base.label_width)
        };
        let stack = min_control > 0.0
            && width > 0.0
            && !self.label().is_empty()
            && bounds.width < width + base.control_gap + min_control;
        let label_width = if stack { 0.0 } else { width };
        let form = FormLayout::new(FormRowOptions {
            label_width,
            control_gap: if label_width == 0.0 {
                0.0
            } else {
                base.control_gap
            },
            ..base
        });
        (
            form,
            if stack {
                base.label_height + base.control_gap * 0.5
            } else {
                0.0
            },
        )
    }

    /// Address this row for targeted content replacement.
    pub fn with_key(mut self, key: String) -> Self {
        self.key = Some(key);
        self
    }

    /// Set an explicit row height for taller controls.
    pub fn with_height(mut self, height: f32) -> Self {
        self.height = PropertyRowHeight::Fixed(height.max(1.0));
        self
    }

    /// Show an optional hover explanation for this whole property row.
    pub fn with_tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Optional hover explanation attached to this row.
    pub fn tooltip(&self) -> Option<&str> {
        self.tooltip.as_deref()
    }

    /// Reserve at least `minimum` points and stretch to the panel's bottom edge.
    /// Use for a final row such as a scrollable mixer bank.
    pub fn with_remaining_height(mut self, minimum: f32) -> Self {
        self.height = PropertyRowHeight::Remaining(minimum.max(1.0));
        self
    }

    /// Fit the row to its control's measured height at the available lane width.
    ///
    /// The theme's default row height remains the minimum. Wrapped text and
    /// compound controls can grow without clipping or overlapping later rows.
    pub fn with_content_height(mut self) -> Self {
        self.height = PropertyRowHeight::Content;
        self
    }

    /// Row label.
    pub fn label(&self) -> &str {
        self.label.text()
    }

    /// Current laid out row bounds.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    fn height(&self, fallback: f32, control_constraint: LayoutConstraint) -> f32 {
        match self.height {
            PropertyRowHeight::Default => fallback,
            PropertyRowHeight::Fixed(height) | PropertyRowHeight::Remaining(height) => height,
            PropertyRowHeight::Content => {
                self.control.measure(control_constraint).height.max(fallback)
            }
        }
        .max(1.0)
    }

    fn measure_control(
        &self,
        form: &FormLayout,
        bounds: Rect,
        fallback: f32,
        remaining: f32,
    ) -> (f32, Size) {
        let limit = match self.height {
            PropertyRowHeight::Default => fallback,
            PropertyRowHeight::Fixed(height) => height,
            PropertyRowHeight::Remaining(minimum) => remaining.max(minimum),
            PropertyRowHeight::Content => f32::MAX,
        };
        let mut constraint = if self.full_width {
            LayoutConstraint {
                min: Size::ZERO,
                max: Size::new(bounds.width, limit),
            }
        } else {
            form.control_constraint(bounds, limit)
        };
        constraint.max.width = constraint.max.width.min(self.control.max_layout_width());
        let measured = self.control.measure(constraint);
        let height = match self.height {
            PropertyRowHeight::Content => measured.height.max(fallback),
            _ => limit,
        };
        (height.max(1.0), measured)
    }
}

/// A titled group of property rows.
pub struct PropertySection {
    title: Label,
    rows: Vec<PropertyRow>,
    selected: bool,
    select_action: Option<Action>,
    bounds: Rect,
    header_bounds: Rect,
    header_position: Point,
}

impl PropertySection {
    /// Create an empty property section.
    pub fn new(title: impl Into<String>) -> Self {
        let visual = PropertyPanelVisualTokens::default();
        Self {
            title: Label::new(title.into())
                .with_font_size(visual.section_title_font_size)
                .with_padding(0.0, 0.0),
            rows: Vec::new(),
            selected: false,
            select_action: None,
            bounds: Rect::ZERO,
            header_bounds: Rect::ZERO,
            header_position: Point::ZERO,
        }
    }

    /// Append one row and return the section for builder-style construction.
    pub fn with_row(mut self, row: PropertyRow) -> Self {
        self.rows.push(row);
        self
    }

    /// Set whether this section represents the active nested selection.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Dispatch an action when the section background/header is clicked.
    ///
    /// Child row controls receive events first; this action is only a fallback
    /// for clicks that do not belong to an inner control.
    pub fn on_select(mut self, action: impl Into<Option<Action>>) -> Self {
        self.select_action = action.into();
        self
    }

    /// Append one row.
    pub fn push_row(&mut self, row: PropertyRow) {
        self.rows.push(row);
    }

    /// Section title.
    pub fn title(&self) -> &str {
        self.title.text()
    }

    /// Number of rows in this section.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

struct PropertyPanelEmptyState {
    title: Label,
    description: Label,
    icon: Option<VectorIcon>,
    icon_bounds: Rect,
}

impl PropertyPanelEmptyState {
    fn new(title: impl Into<String>, description: impl Into<String>) -> Self {
        let visual = PropertyPanelVisualTokens::default();
        Self {
            title: Label::new(title.into())
                .with_font_size(visual.empty_title_font_size)
                .with_padding(0.0, 0.0),
            description: Label::new(description.into())
                .secondary()
                .with_font_size(visual.empty_description_font_size)
                .with_padding(0.0, 0.0)
                .wrapped(),
            icon: None,
            icon_bounds: Rect::ZERO,
        }
    }

    fn measure_content(&self, width: f32, visual: &PropertyPanelVisualTokens) -> (Size, Size, f32) {
        let constraint = LayoutConstraint {
            min: Size::ZERO,
            max: Size::new(width.clamp(1.0, visual.empty_max_width), f32::MAX),
        };
        let title = self.title.measure(constraint);
        let description = self.description.measure(constraint);
        let height = title.height + visual.empty_description_gap + description.height;
        (title, description, height)
    }

    fn with_icon(mut self, icon: VectorIcon) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// Inspector-style property panel with labeled rows.
pub struct PropertyPanel {
    id: WidgetId,
    title: Label,
    subtitle: Option<Label>,
    paint_background: bool,
    show_header_text: bool,
    empty_state: Option<PropertyPanelEmptyState>,
    sections: Vec<PropertySection>,
    row_gap: f32,
    min_control_width: f32,
    options: PropertyPanelOptions,
    bounds: Rect,
}

impl PropertyPanel {
    /// Create a property panel with default layout options.
    pub fn new(title: impl Into<String>) -> Self {
        Self::with_options(title, PropertyPanelOptions::default())
    }

    /// Create a property panel with explicit layout options.
    pub fn with_options(title: impl Into<String>, options: PropertyPanelOptions) -> Self {
        let visual = PropertyPanelVisualTokens::default();
        Self {
            id: WidgetId::new(),
            title: Label::new(title.into())
                .with_font_size(visual.title_font_size)
                .with_padding(0.0, 0.0),
            subtitle: None,
            paint_background: true,
            show_header_text: true,
            empty_state: None,
            sections: Vec::new(),
            options,
            row_gap: 0.0,
            min_control_width: 0.0,
            bounds: Rect::ZERO,
        }
    }

    /// Reserve space between sibling rows, outside the controls' hit areas.
    pub fn with_row_gap(mut self, gap: f32) -> Self {
        self.row_gap = gap.max(0.0);
        self
    }

    /// Place labels above their controls when a side label would leave too little room.
    pub fn with_min_control_width(mut self, width: f32) -> Self {
        self.min_control_width = width.max(0.0);
        self
    }

    /// Set the optional subtitle.
    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        let visual = PropertyPanelVisualTokens::default();
        self.subtitle = Some(
            Label::new(subtitle.into())
                .muted()
                .with_font_size(visual.subtitle_font_size)
                .with_padding(0.0, 0.0),
        );
        self
    }

    /// Use compact embedded chrome when the host panel already supplies title text.
    pub fn with_embedded_panel_chrome(mut self) -> Self {
        self.show_header_text = false;
        self
    }

    /// Use the enclosing dialog's fill and padding for a continuous form surface.
    pub fn on_dialog_surface(mut self) -> Self {
        self.show_header_text = false;
        self.paint_background = false;
        self.options.margin = mondrian_ui_theme::current_theme().spacing.xs;
        self
    }

    /// Replace row content with a compact empty state.
    pub fn with_empty_state(
        mut self,
        title: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.empty_state = Some(PropertyPanelEmptyState::new(title, description));
        self.sections.clear();
        self
    }

    /// Add an optional quiet icon to the empty state.
    pub fn with_empty_state_icon(mut self, icon: VectorIcon) -> Self {
        if let Some(empty_state) = self.empty_state.take() {
            self.empty_state = Some(empty_state.with_icon(icon));
        }
        self
    }

    /// Append a section and return the panel for builder-style construction.
    pub fn with_section(mut self, section: PropertySection) -> Self {
        self.sections.push(section);
        self
    }

    /// Append a section.
    pub fn push_section(&mut self, section: PropertySection) {
        self.sections.push(section);
    }

    /// Detach the final section without rebuilding controls in earlier sections.
    pub fn pop_section(&mut self) -> Option<PropertySection> {
        self.sections.pop()
    }

    /// Number of sections.
    pub fn section_count(&self) -> usize {
        self.sections.len()
    }

    fn content_rect(&self) -> Rect {
        self.bounds.inset(self.options.margin, self.options.margin)
    }

    fn header_height(&self) -> f32 {
        let visual = PropertyPanelVisualTokens::default();
        if !self.show_header_text {
            return 0.0;
        }
        if self.subtitle.is_some() {
            visual.header_with_subtitle_height
        } else {
            visual.header_without_subtitle_height
        }
    }

    fn row_at_child_index(&self, index: usize) -> Option<&PropertyRow> {
        let mut remaining = index;
        for section in &self.sections {
            if remaining < section.rows.len() {
                return section.rows.get(remaining);
            }
            remaining -= section.rows.len();
        }
        None
    }

    /// Replace the control in one keyed row, keeping its label and layout.
    pub fn replace_row_control(
        &mut self,
        key: &str,
        replacement: impl FnOnce() -> PropertyRow,
    ) -> bool {
        let Some(row) = self
            .sections
            .iter_mut()
            .flat_map(|section| &mut section.rows)
            .find(|row| row.key.as_deref() == Some(key))
        else {
            return false;
        };
        let mut control = replacement().control;
        control.layout(row.control_bounds);
        row.control = control;
        true
    }

    fn row_at_child_index_mut(&mut self, index: usize) -> Option<&mut PropertyRow> {
        let mut remaining = index;
        for section in &mut self.sections {
            if remaining < section.rows.len() {
                return section.rows.get_mut(remaining);
            }
            remaining -= section.rows.len();
        }
        None
    }

    fn update_row_tooltips(&mut self, position: Point, ctx: &mut EventContext) {
        let mut hide_stale = false;
        let mut show = None;
        for section in self.sections.iter_mut().rev() {
            for row in section.rows.iter_mut().rev() {
                if row.bounds.contains(position) {
                    if let Some(tooltip) = row.tooltip.clone() {
                        show = Some((
                            tooltip,
                            Point::new(row.bounds.x, row.bounds.y + row.bounds.height),
                        ));
                        row.tooltip_visible = true;
                    }
                } else if row.tooltip_visible {
                    hide_stale = true;
                    row.tooltip_visible = false;
                }
            }
        }
        // Hide first: a previously visible row can be visited after the new
        // hovered row in reverse paint order, and must not clear its tooltip.
        if hide_stale {
            ctx.tooltip.hide();
        }
        if let Some((tooltip, position)) = show {
            ctx.tooltip.show(tooltip, position);
        }
    }
}

impl PropertyPanel {
    fn place_rows(&mut self, bounds: Rect, scroll: bool) {
        self.bounds = bounds;
        let visual = PropertyPanelVisualTokens::default();
        let content = self.content_rect();
        let form_options = self.options.form_row_options();
        let header_height = self.header_height();

        if self.show_header_text {
            self.title.layout(Rect::new(
                content.x,
                content.y + visual.header_title_y_offset,
                content.width,
                visual.header_title_height,
            ));
            if let Some(subtitle) = &mut self.subtitle {
                subtitle.layout(Rect::new(
                    content.x,
                    content.y + visual.header_subtitle_y_offset,
                    content.width,
                    visual.header_subtitle_height,
                ));
            }
        }

        if let Some(empty_state) = &mut self.empty_state {
            let (title, description, text_height) =
                empty_state.measure_content(content.width, &visual);
            let available = (content.height - header_height).max(0.0);
            let icon_height = visual.empty_icon_size + visual.empty_icon_text_gap;
            let show_icon = empty_state.icon.is_some()
                && content.width >= visual.empty_icon_size
                && text_height + icon_height <= available;
            let block_height = text_height + if show_icon { icon_height } else { 0.0 };
            let center = content.x + content.width * 0.5;
            let mut top = content.y + header_height + (available - block_height).max(0.0) * 0.5;
            empty_state.icon_bounds = if show_icon {
                let size = visual.empty_icon_size;
                let rect = Rect::new(center - size * 0.5, top, size, size);
                top += icon_height;
                rect
            } else {
                Rect::ZERO
            };
            empty_state.title.layout(Rect::new(
                center - title.width * 0.5,
                top,
                title.width,
                title.height,
            ));
            empty_state.description.layout(Rect::new(
                center - description.width * 0.5,
                top + title.height + visual.empty_description_gap,
                description.width,
                description.height,
            ));
            return;
        }

        let mut y = content.y + header_height;

        for section in &mut self.sections {
            if !section.title().is_empty() {
                section.header_position =
                    Point::new(content.x, y + visual.section_header_title_y_offset);
                section.header_bounds =
                    Rect::new(content.x, y, content.width, visual.section_header_height);
                section.title.layout(Rect::new(
                    content.x,
                    section.header_position.y,
                    content.width,
                    visual.section_header_title_height,
                ));
                y += visual.section_header_height;
            } else {
                section.header_bounds = Rect::ZERO;
            }

            let section_top = y;
            for (index, row) in section.rows.iter_mut().enumerate() {
                if index > 0 {
                    y += self.row_gap;
                }
                let (form_layout, top) =
                    row.form_layout(form_options, content, self.min_control_width);
                let reuse = scroll && row.bounds.height > top;
                let (row_h, control_height) = if reuse {
                    (row.bounds.height - top, row.control_bounds.height)
                } else {
                    let (height, measured) = row.measure_control(
                        &form_layout,
                        content,
                        self.options.row_height,
                        content.y + content.height - y - top,
                    );
                    (height, measured.height)
                };
                let mut rects = form_layout.row_rects(
                    content,
                    y + top,
                    row_h,
                    self.options.row_height,
                    control_height,
                );
                if top > 0.0 {
                    rects.label = Rect::new(content.x, y, content.width, form_options.label_height);
                }
                row.bounds = Rect::new(content.x, y, content.width, row_h + top);
                rects.control.width = rects.control.width.min(row.control.max_layout_width());
                row.control_bounds = rects.control;
                if row.full_width {
                    row.control_bounds = row.bounds;
                }
                let indent = row.label_indent.min(rects.label.width);
                let label_bounds = Rect::new(
                    rects.label.x + indent,
                    rects.label.y,
                    rects.label.width - indent,
                    rects.label.height,
                );
                row.label_position = label_bounds.min();
                row.label.layout(label_bounds);
                if row.full_width {
                    row.label_position = Point::ZERO;
                    row.label.layout(Rect::ZERO);
                }
                if reuse {
                    row.control.layout_after_scroll(rects.control);
                } else {
                    row.control.layout(rects.control);
                }
                y += row_h + top;
            }
            section.bounds = Rect::new(
                content.x - visual.section_bounds_inset_x,
                section_top,
                content.width + visual.section_bounds_inset_x * 2.0,
                (y - section_top).max(0.0),
            );
            y += self.options.section_gap;
        }
    }
}

impl Widget for PropertyPanel {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let visual = PropertyPanelVisualTokens::default();
        if let Some(empty_state) = &self.empty_state {
            let width =
                constraint.max.width.min(visual.preferred_width) - self.options.margin * 2.0;
            let (_, _, height) = empty_state.measure_content(width, &visual);
            let preferred = Size::new(
                visual.preferred_width,
                self.options.margin * 2.0
                    + self.header_height()
                    + visual.empty_state_height.max(height),
            );
            return constraint.constrain(preferred);
        }
        let fits_content = self.min_control_width > 0.0
            || self
                .sections
                .iter()
                .flat_map(|section| &section.rows)
                .any(|row| matches!(row.height, PropertyRowHeight::Content));
        let preferred_width = if fits_content
            && constraint.max.width.is_finite()
            && constraint.max.width < f32::MAX
        {
            constraint.max.width
        } else {
            visual.preferred_width
        };
        let width = constraint.constrain(Size::new(preferred_width, 0.0)).width;
        let content =
            Rect::new(0.0, 0.0, width, 0.0).inset(self.options.margin, self.options.margin);
        let form_options = self.options.form_row_options();
        let rows_height: f32 = self
            .sections
            .iter()
            .flat_map(|section| section.rows.iter())
            .map(|row| {
                let (form, top) = row.form_layout(form_options, content, self.min_control_width);
                let mut constraint = form.control_constraint(content, f32::MAX);
                constraint.max.width = constraint.max.width.min(row.control.max_layout_width());
                top + row.height(self.options.row_height, constraint)
            })
            .sum();
        let section_headers =
            self.sections.iter().filter(|section| !section.title().is_empty()).count();
        let row_gaps: usize =
            self.sections.iter().map(|section| section.rows.len().saturating_sub(1)).sum();
        let section_gaps = self.sections.len().saturating_sub(1);
        let preferred = Size::new(
            width,
            self.options.margin * 2.0
                + self.header_height()
                + rows_height
                + row_gaps as f32 * self.row_gap
                + section_headers as f32 * visual.section_header_height
                + section_gaps as f32 * self.options.section_gap,
        );
        constraint.constrain(preferred)
    }

    fn layout(&mut self, bounds: Rect) {
        self.place_rows(bounds, false);
    }

    fn layout_after_scroll(&mut self, bounds: Rect) {
        let reuse = self.bounds.width == bounds.width && self.bounds.height == bounds.height;
        self.place_rows(bounds, reuse);
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::MouseMove { position, .. } = event {
            self.update_row_tooltips(*position, ctx);
        }
        for section in self.sections.iter_mut().rev() {
            for row in section.rows.iter_mut().rev() {
                if row.control.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
            }
            if let UiEvent::MouseDown { position, button: MouseButton::Left, .. } = event
                && (section.bounds.contains(*position) || section.header_bounds.contains(*position))
                && let Some(action) = section.select_action.clone()
            {
                (ctx.dispatch)(action);
                ctx.request_repaint();
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }

    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::MouseMove { position, .. } = event {
            self.update_row_tooltips(*position, ctx);
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let colors = &ctx.theme.colors;
        let visual = PropertyPanelVisualTokens::from_theme(ctx.theme);
        if self.paint_background {
            ctx.encoder.draw_rect(self.bounds, colors.card, visual.panel_radius);
        }
        if self.show_header_text {
            self.title.paint(ctx);
            if let Some(subtitle) = &self.subtitle {
                subtitle.paint(ctx);
            }
        }
        if let Some(empty_state) = &self.empty_state {
            if let Some(icon) = &empty_state.icon
                && empty_state.icon_bounds.width > 0.0
            {
                let color = color_with_alpha(colors.text_tertiary, visual.empty_icon_alpha);
                icon.paint(ctx, empty_state.icon_bounds, color);
            }
            empty_state.title.paint(ctx);
            empty_state.description.paint(ctx);
            return;
        }

        for (index, section) in self.sections.iter().enumerate() {
            if section.header_bounds.height > 0.0 && (index != 0 || self.show_header_text) {
                let y = section.header_bounds.y;
                ctx.encoder.draw_rect(
                    Rect::new(
                        section.header_bounds.x,
                        y,
                        section.header_bounds.width,
                        visual.section_divider_height,
                    ),
                    color_with_alpha(colors.border, visual.section_divider_alpha),
                    visual.panel_radius,
                );
            }
            if section.bounds.height > 0.0 && section.selected {
                ctx.encoder.draw_rect(
                    Rect::new(
                        section.bounds.x,
                        section.bounds.y,
                        section.bounds.width,
                        section.bounds.height,
                    ),
                    color_with_alpha(colors.primary, visual.section_selected_alpha),
                    visual.section_selected_radius,
                );
            }
            if !section.title().is_empty() {
                section.title.paint(ctx);
            }
            for row in &section.rows {
                // Rows have a hard clip. Their popups still paint separately
                // in paint_overlay, even when the anchor has scrolled away.
                if !row.bounds.intersects(&ctx.clip_rect) {
                    continue;
                }
                ctx.push_clip(row.bounds);
                if !row.full_width {
                    row.label.paint(ctx);
                }
                ctx.push_clip(row.control_bounds);
                row.control.paint(ctx);
                ctx.pop_clip();
                ctx.pop_clip();
            }
        }
    }

    fn paint_overlay(&self, ctx: &mut PaintContext) {
        for section in &self.sections {
            for row in &section.rows {
                row.control.paint_overlay(ctx);
            }
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
            || self
                .sections
                .iter()
                .flat_map(|section| section.rows.iter())
                .any(|row| row.control.hit_test(point))
    }

    fn child_count(&self) -> usize {
        self.sections.iter().map(|section| section.rows.len()).sum()
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.row_at_child_index(index).map(|row| row.control.as_ref())
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match self.row_at_child_index_mut(index) {
            Some(row) => Some(row.control.as_mut()),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{make_event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use crate::Slider;
    use mondrian_core::Color;
    use mondrian_editor_state::Action;
    use mondrian_ui_core::tooltip::{TooltipManager, TooltipState};
    use mondrian_ui_core::widget::DrawCommandEncoder;
    use mondrian_ui_theme::ThemePreset;
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct ProbeWidget {
        id: WidgetId,
        bounds: Rect,
        handled: Rc<Cell<bool>>,
    }

    impl ProbeWidget {
        fn new(handled: Rc<Cell<bool>>) -> Self {
            Self { id: WidgetId::new(), bounds: Rect::ZERO, handled }
        }
    }

    impl Widget for ProbeWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, constraint: LayoutConstraint) -> Size {
            constraint.constrain(Size::new(80.0, 24.0))
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            if matches!(event, UiEvent::MouseDown { .. }) {
                self.handled.set(true);
                EventResult::Handled
            } else {
                EventResult::Ignored
            }
        }

        fn paint(&self, _ctx: &mut PaintContext) {}

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    struct ConstraintRecordingWidget {
        id: WidgetId,
        seen: Rc<RefCell<Vec<LayoutConstraint>>>,
        bounds: Rect,
    }

    impl ConstraintRecordingWidget {
        fn new(seen: Rc<RefCell<Vec<LayoutConstraint>>>) -> Self {
            Self { id: WidgetId::new(), seen, bounds: Rect::ZERO }
        }
    }

    impl Widget for ConstraintRecordingWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, constraint: LayoutConstraint) -> Size {
            self.seen.borrow_mut().push(constraint);
            constraint.constrain(Size::new(80.0, 24.0))
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, _ctx: &mut PaintContext) {}

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    struct WidthAwareProbeWidget {
        id: WidgetId,
        seen: Rc<RefCell<Vec<LayoutConstraint>>>,
        bounds: Rect,
    }

    impl WidthAwareProbeWidget {
        fn new(seen: Rc<RefCell<Vec<LayoutConstraint>>>) -> Self {
            Self { id: WidgetId::new(), seen, bounds: Rect::ZERO }
        }
    }

    impl Widget for WidthAwareProbeWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, constraint: LayoutConstraint) -> Size {
            self.seen.borrow_mut().push(constraint);
            let height = if constraint.max.width >= 220.0 {
                48.0
            } else {
                24.0
            };
            constraint.constrain(Size::new(48.0, height))
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, _ctx: &mut PaintContext) {}

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    #[derive(Default)]
    struct RecordingEncoder {
        rects: usize,
        rect_bounds: Vec<Rect>,
        rect_colors: Vec<Color>,
        rect_radii: Vec<f32>,
        texts: Vec<String>,
        text_font_sizes: Vec<f32>,
        clips: Vec<Rect>,
        clip_pops: usize,
    }

    impl DrawCommandEncoder for RecordingEncoder {
        fn push_clip(&mut self, bounds: Rect) {
            self.clips.push(bounds);
        }

        fn pop_clip(&mut self) {
            self.clip_pops += 1;
        }

        fn draw_rect(&mut self, bounds: Rect, color: Color, corner_radius: f32) {
            self.rects += 1;
            self.rect_bounds.push(bounds);
            self.rect_colors.push(color);
            self.rect_radii.push(corner_radius);
        }

        fn draw_line(
            &mut self,
            _start: Point,
            _end: Point,
            _width: f32,
            _color: mondrian_core::Color,
        ) {
        }

        fn draw_text(
            &mut self,
            text: &str,
            font_size: f32,
            _position: Point,
            _color: mondrian_core::Color,
        ) {
            self.texts.push(text.to_string());
            self.text_font_sizes.push(font_size);
        }

        fn draw_text_box(
            &mut self,
            text: &str,
            font_size: f32,
            _position: Point,
            _max_width: f32,
            _color: mondrian_core::Color,
        ) {
            self.texts.push(text.to_string());
            self.text_font_sizes.push(font_size);
        }

        fn push_translate(&mut self, _offset: glam::Vec2) {}

        fn pop_transform(&mut self) {}
    }

    struct OverflowPaintWidget {
        id: WidgetId,
        bounds: Rect,
    }

    impl OverflowPaintWidget {
        fn new() -> Self {
            Self { id: WidgetId::new(), bounds: Rect::ZERO }
        }
    }

    impl Widget for OverflowPaintWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, constraint: LayoutConstraint) -> Size {
            constraint.constrain(Size::new(80.0, 20.0))
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, ctx: &mut PaintContext) {
            ctx.encoder.draw_rect(self.bounds.inset(-200.0, -200.0), Color::WHITE, 0.0);
        }

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    #[test]
    fn property_panel_options_follow_theme_spacing() {
        let mut theme = ThemePreset::Dark.build();
        theme.spacing.panel_inner_margin = (14.0, 16.0);
        theme.spacing.property_row_height = 32.0;
        theme.spacing.border_emphasis = 3.0;
        theme.spacing.md = 12.0;
        theme.spacing.sm = 5.0;

        let options = PropertyPanelOptions::from_theme(&theme);

        assert_eq!(
            options,
            PropertyPanelOptions {
                margin: 14.0,
                label_width: 96.0,
                row_height: 35.0,
                control_gap: 12.0,
                section_gap: 5.0,
            }
        );
    }

    #[test]
    fn property_panel_visual_tokens_follow_theme_spacing_and_typography() {
        let mut theme = ThemePreset::Dark.build();
        theme.spacing.panel_inner_margin = (14.0, 16.0);
        theme.spacing.property_row_height = 32.0;
        theme.spacing.border_emphasis = 3.0;
        theme.spacing.md = 12.0;
        theme.spacing.sm = 5.0;
        theme.spacing.radius_none = 0.5;
        theme.spacing.radius_sm = 7.0;
        theme.spacing.tooltip_max_width = 300.0;
        theme.spacing.xl = 50.0;
        theme.spacing.interact_height = 34.0;
        theme.spacing.border_standard = 2.0;
        theme.typography.small.font_size = 13.0;
        theme.typography.small.line_height = 17.0;
        theme.typography.body.font_size = 15.0;
        theme.typography.body.line_height = 21.0;
        theme.typography.metadata.font_size = 10.0;
        theme.typography.large.line_height = 25.0;

        let visual = PropertyPanelVisualTokens::from_theme(&theme);

        assert_eq!(visual.options.margin, 14.0);
        assert_eq!(visual.panel_radius, 0.5);
        assert_eq!(visual.title_font_size, 14.0);
        assert_eq!(visual.subtitle_font_size, 10.0);
        assert_eq!(visual.row_label_font_size, 13.0);
        assert_eq!(
            visual.section_title_font_size,
            theme.typography.body.font_size
        );
        assert_eq!(visual.header_title_y_offset, 16.0);
        assert_eq!(visual.header_title_height, 20.0);
        assert_eq!(visual.header_subtitle_y_offset, 32.0);
        assert_eq!(visual.header_with_subtitle_height, 44.0);
        assert_eq!(visual.header_without_subtitle_height, 25.0);
        assert_eq!(visual.preferred_width, 300.0);
        assert_eq!(visual.empty_state_height, 111.0);
        assert_eq!(visual.empty_max_width, 235.0);
        assert_eq!(visual.empty_icon_size, 34.0);
        assert_eq!(visual.empty_icon_text_gap, 12.0);
        assert_eq!(visual.empty_description_gap, 5.0);
        assert_eq!(visual.section_header_height, 31.0);
        assert!(
            visual.section_header_title_y_offset + visual.section_header_title_height
                <= visual.section_header_height
        );
        assert_eq!(visual.section_divider_height, 2.0);
        assert_eq!(visual.section_selected_radius, 7.0);
    }

    #[test]
    fn property_panel_visual_tokens_keep_cramped_theme_dimensions_safe() {
        let mut theme = ThemePreset::Dark.build();
        theme.spacing.tooltip_max_width = 20.0;
        theme.spacing.xl = 48.0;
        theme.spacing.md = 24.0;
        theme.spacing.border_emphasis = 8.0;
        theme.spacing.property_row_height = 2.0;
        theme.spacing.interact_height = 0.0;
        theme.typography.small.line_height = 0.0;
        theme.typography.body.line_height = 0.0;
        theme.typography.large.line_height = 0.0;

        let visual = PropertyPanelVisualTokens::from_theme(&theme);

        assert_eq!(visual.empty_max_width, 1.0);
        assert_eq!(visual.empty_icon_size, 1.0);
        assert_eq!(visual.header_without_subtitle_height, 1.0);
        assert_eq!(visual.section_header_height, theme.spacing.sm * 2.0);
        assert_eq!(visual.empty_description_gap, theme.spacing.sm);
    }

    #[test]
    fn remaining_row_fits_viewport_and_preserves_its_scroll_minimum() {
        let mut panel = PropertyPanel::new("Mixer").with_embedded_panel_chrome().with_section(
            PropertySection::new("")
                .with_row(PropertyRow::new("", Box::new(Label::new("Toolbar"))))
                .with_row(
                    PropertyRow::new(
                        "",
                        Box::new(
                            crate::ScrollView::new(Some(Box::new(Label::new("Strips"))))
                                .with_axes(crate::ScrollAxes::Horizontal),
                        ),
                    )
                    .with_label_width(0.0)
                    .with_remaining_height(180.0),
                ),
        );
        let min = panel.measure(LayoutConstraint::LOOSE).height;
        for height in [min + 120.0, min, min - 30.0, min + 60.0] {
            panel.layout(Rect::new(0.0, 44.0, 400.0, height));
            let row = &panel.sections[0].rows[1];
            assert_eq!(row.bounds.height, 180.0 + (height - min).max(0.0));
            assert_eq!(row.control_bounds.height, row.bounds.height);
            assert_eq!(
                row.bounds.y + row.bounds.height,
                44.0 + height.max(min) - panel.options.margin
            );
        }
    }

    #[test]
    fn scroll_moves_nested_hit_targets_without_measuring_again_until_resize() {
        use crate::{FlexChild, FlexContainer};
        let seen = Rc::new(RefCell::new(Vec::new()));
        let field = ConstraintRecordingWidget::new(Rc::clone(&seen));
        let fields = FlexContainer::row(vec![FlexChild::flex(Box::new(field), 1.0)]);
        let mut panel = PropertyPanel::new("Inspector")
            .with_embedded_panel_chrome()
            .with_min_control_width(176.0)
            .with_section(
                PropertySection::new("")
                    .with_row(PropertyRow::new("Scale", Box::new(fields)).with_content_height()),
            );
        let mut bounds = Rect::new(0.0, 100.0, 374.0, 300.0);
        panel.layout(bounds);
        let center = panel.sections[0].rows[0].control_bounds.center();
        let field = |panel: &PropertyPanel, point| {
            panel.child(0).unwrap().child(0).unwrap().hit_test(point)
        };
        assert!(field(&panel, center));
        seen.borrow_mut().clear();
        bounds.y -= 80.0;
        panel.layout_after_scroll(bounds);
        assert!(seen.borrow().is_empty());
        assert!(!field(&panel, center));
        assert!(field(&panel, Point::new(center.x, center.y - 80.0)));
        bounds.width = 210.0;
        panel.layout_after_scroll(bounds);
        assert!(!seen.borrow().is_empty());
        assert!(field(
            &panel,
            panel.sections[0].rows[0].control_bounds.center()
        ));
    }

    #[test]
    fn scrolled_property_panel_paints_only_visible_rows() {
        let mut panel = PropertyPanel::new("Inspector")
            .with_embedded_panel_chrome()
            .with_row_gap(8.0)
            .with_section(
                PropertySection::new("")
                    .with_row(PropertyRow::new("Opacity", Box::new(Label::new("100"))))
                    .with_row(PropertyRow::new("Scale", Box::new(Label::new("50")))),
            );
        panel.layout(Rect::new(0.0, 0.0, 374.0, 200.0));
        let theme = ThemePreset::Dark.build();
        for (index, visible, hidden) in [(0, "Opacity", "Scale"), (1, "Scale", "Opacity")] {
            let mut encoder = RecordingEncoder::default();
            let clip = panel.sections[0].rows[index].bounds;
            mondrian_ui_core::TreeWalker::paint_clipped(&panel, &mut encoder, &theme, clip, 1.0);
            assert!(encoder.texts.iter().any(|t| t == visible));
            assert!(!encoder.texts.iter().any(|t| t == hidden));
        }
    }

    #[test]
    fn narrow_inspector_stacks_labels_without_losing_row_gaps_or_scroll_extent() {
        let mut panel = PropertyPanel::new("Inspector")
            .with_embedded_panel_chrome()
            .with_row_gap(8.0)
            .with_min_control_width(176.0)
            .with_section(
                PropertySection::new("Layer")
                    .with_row(PropertyRow::new("Opacity", Box::new(Label::new("100"))))
                    .with_row(
                        PropertyRow::new("", Box::new(Label::new("Value")))
                            .with_label_width(0.0)
                            .with_content_height(),
                    ),
            );
        for width in [374.0, 218.0, 374.0] {
            let size = panel
                .measure(LayoutConstraint { min: Size::ZERO, max: Size::new(width, f32::MAX) });
            panel.layout(Rect::new(0.0, 0.0, width, size.height));
            let first = &panel.sections[0].rows[0];
            let last = &panel.sections[0].rows[1];
            assert_eq!(
                first.control_bounds.x == last.control_bounds.x,
                width < 300.0
            );
            assert_eq!(last.bounds.y - first.bounds.y - first.bounds.height, 8.0);
            assert!(
                (last.bounds.y + last.bounds.height + panel.options.margin - size.height).abs()
                    < 0.01
            );
        }
    }

    #[test]
    fn property_panel_lays_out_rows_and_children() {
        let handled = Rc::new(Cell::new(false));
        let mut panel =
            PropertyPanel::new("Inspector").with_section(PropertySection::new("Clip").with_row(
                PropertyRow::new("Opacity", Box::new(ProbeWidget::new(Rc::clone(&handled)))),
            ));

        panel.layout(Rect::new(10.0, 20.0, 300.0, 200.0));

        assert_eq!(panel.section_count(), 1);
        assert_eq!(panel.child_count(), 1);
        assert!(panel.child(0).is_some());
    }

    #[test]
    fn content_height_rows_reflow_nested_summaries_and_keep_following_rows_clear() {
        use crate::{FlexChild, FlexContainer};
        let summary = FlexContainer::column(vec![
            FlexChild::fixed(Box::new(
                Label::new("Export job with a long localized title".repeat(3))
                    .wrapped()
                    .with_padding(0.0, 0.0),
            )),
            FlexChild::fixed(Box::new(
                Label::new("Broadcast QC findings and color diagnostics ".repeat(12))
                    .wrapped()
                    .with_padding(0.0, 0.0),
            )),
        ])
        .with_gap(4.0);
        let content = FlexContainer::row(vec![
            FlexChild::flex(Box::new(summary), 1.0),
            FlexChild::fixed(Box::new(ProbeWidget::new(Rc::new(Cell::new(false))))),
        ])
        .with_gap(8.0)
        .with_align_items(mondrian_ui_layout::AlignItems::Start);
        let mut panel = PropertyPanel::new("Export").with_embedded_panel_chrome().with_section(
            PropertySection::new("")
                .with_row(PropertyRow::new("Job", Box::new(content)).with_content_height())
                .with_row(PropertyRow::new(
                    "Next",
                    Box::new(ProbeWidget::new(Rc::new(Cell::new(false)))),
                )),
        );
        let mut heights = Vec::new();
        for width in [360.0, 260.0, 360.0] {
            let size = panel
                .measure(LayoutConstraint { min: Size::ZERO, max: Size::new(width, f32::MAX) });
            assert_eq!(
                size.width, width,
                "content height must measure at the scroll viewport width"
            );
            panel.layout(Rect::new(0.0, 0.0, width, size.height));
            let first = &panel.sections[0].rows[0];
            let next = &panel.sections[0].rows[1];
            let full = first.control.measure(LayoutConstraint {
                min: Size::ZERO,
                max: Size::new(first.control_bounds.width, f32::MAX),
            });
            assert!(
                (first.control_bounds.height - full.height).abs() < 0.01,
                "wrapped summary must fit the control clip"
            );
            assert!(next.bounds.y >= first.bounds.y + first.bounds.height);
            assert!(next.bounds.y + next.bounds.height <= size.height);
            let cancel = first.control.child(1).expect("cancel control");
            let summary = first.control.child(0).expect("summary");
            assert!(cancel.hit_test(Point::new(
                first.control_bounds.x + first.control_bounds.width - 1.0,
                first.control_bounds.y + 1.0
            )));
            assert!(
                summary
                    .measure(LayoutConstraint {
                        min: Size::ZERO,
                        max: Size::new((first.control_bounds.width - 88.0).max(0.0), f32::MAX)
                    })
                    .height
                    <= first.control_bounds.height + 0.01
            );
            heights.push(first.bounds.height);
        }
        assert!(
            heights[1] > heights[0],
            "narrower text must reserve more vertical space"
        );
        assert_eq!(
            heights[0], heights[2],
            "resizing back must not retain stale height"
        );
    }

    #[test]
    fn property_panel_supports_explicit_tall_rows() {
        let handled = Rc::new(Cell::new(false));
        let mut panel =
            PropertyPanel::new("Inspector").with_section(PropertySection::new("Curves").with_row(
                PropertyRow::new("Opacity", Box::new(ProbeWidget::new(handled))).with_height(118.0),
            ));
        let measured = panel.measure(LayoutConstraint::LOOSE);

        panel.layout(Rect::new(0.0, 0.0, 300.0, measured.height));

        let row = &panel.sections[0].rows[0];
        assert_eq!(row.bounds.height, 118.0);
        assert_eq!(row.label_position.y, row.bounds.y + 4.0);
        assert!(measured.height >= 118.0 + panel.options.margin * 2.0);
    }

    #[test]
    fn content_height_rows_keep_wrapped_details_and_following_rows_inside_measured_panel() {
        use crate::{FlexChild, FlexContainer};

        let details = "Export color health failed. Inspect the source color contract and GPU stage evidence. ".repeat(8);
        let summary = FlexContainer::column(vec![
            FlexChild::fixed(Box::new(
                Label::new("Completed / 100%").with_padding(0.0, 0.0),
            )),
            FlexChild::fixed(Box::new(
                Label::new(details).wrapped().with_padding(0.0, 0.0),
            )),
        ])
        .with_gap(4.0);
        let mut panel = PropertyPanel::new("Export").with_section(
            PropertySection::new("Queue")
                .with_row(PropertyRow::new("Job", Box::new(summary)).with_content_height())
                .with_row(PropertyRow::new("Next", Box::new(Label::new("Pending")))),
        );
        let mut heights = Vec::new();
        for width in [320.0, 640.0] {
            let measured = panel
                .measure(LayoutConstraint { min: Size::ZERO, max: Size::new(width, f32::MAX) });
            assert_eq!(measured.width, width);
            panel.layout(Rect::new(0.0, 0.0, width, measured.height));
            let rows = &panel.sections[0].rows;
            let intrinsic = rows[0].control.measure(LayoutConstraint {
                min: Size::ZERO,
                max: Size::new(rows[0].control_bounds.width, f32::MAX),
            });
            assert!((rows[0].control_bounds.height - intrinsic.height).abs() < 0.01);
            assert!(rows[1].bounds.y >= rows[0].bounds.y + rows[0].bounds.height);
            assert!(
                (rows[1].bounds.y + rows[1].bounds.height + panel.options.margin - measured.height)
                    .abs()
                    < 0.01
            );
            heights.push(rows[0].bounds.height);
        }
        assert!(
            heights[0] > heights[1],
            "narrow details must occupy more lines"
        );
    }

    #[test]
    fn property_panel_measures_controls_with_form_lane_constraint() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Clip").with_row(PropertyRow::new(
                "Opacity",
                Box::new(ConstraintRecordingWidget::new(Rc::clone(&seen))),
            )),
        );

        panel.layout(Rect::new(0.0, 0.0, 300.0, 180.0));

        assert_eq!(
            seen.borrow().as_slice(),
            &[LayoutConstraint { min: Size::ZERO, max: Size::new(182.0, 30.0) }]
        );
        assert_eq!(panel.sections[0].rows[0].control_bounds.width, 182.0);
    }

    #[test]
    fn full_width_row_spans_content_and_skips_label_lane() {
        let handled = Rc::new(Cell::new(false));
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Matrix")
                .with_row(PropertyRow::full_width(Box::new(ProbeWidget::new(
                    Rc::clone(&handled),
                ))))
                .with_row(PropertyRow::new(
                    "Next",
                    Box::new(ProbeWidget::new(Rc::clone(&handled))),
                )),
        );
        panel.layout(Rect::new(10.0, 20.0, 300.0, 200.0));
        let content = panel.content_rect();
        let rows = &panel.sections[0].rows;
        let full = &rows[0];
        let next = &rows[1];

        assert_eq!(full.control_bounds.x, content.x);
        assert_eq!(full.control_bounds.width, content.width);
        assert_eq!(full.bounds, full.control_bounds);
        assert_eq!(full.label(), "");
        assert_eq!(full.label_position, Point::ZERO);
        assert!(
            next.bounds.y >= full.bounds.y + full.bounds.height,
            "following labeled row must start below the full-width row"
        );
        assert_eq!(
            next.control_bounds.x,
            content.x + panel.options.label_width + panel.options.control_gap
        );
        assert_eq!(panel.child_count(), 2);

        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 320.0, 220.0),
        };
        panel.paint(&mut ctx);
        assert_eq!(
            encoder.clips.iter().filter(|clip| **clip == full.bounds).count(),
            2
        );
        assert!(!encoder.texts.iter().any(String::is_empty));
        assert!(encoder.texts.contains(&"Next".to_string()));
        assert_eq!(encoder.clip_pops, encoder.clips.len());
    }

    #[test]
    fn full_width_content_row_measures_full_width_and_keeps_following_row_below() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Matrix")
                .with_row(
                    PropertyRow::full_width(Box::new(WidthAwareProbeWidget::new(Rc::clone(&seen))))
                        .with_content_height(),
                )
                .with_row(PropertyRow::new(
                    "Next",
                    Box::new(ProbeWidget::new(Rc::new(Cell::new(false)))),
                )),
        );
        let measured =
            panel.measure(LayoutConstraint { min: Size::ZERO, max: Size::new(300.0, f32::MAX) });
        panel.layout(Rect::new(0.0, 0.0, 300.0, measured.height));
        let content_width = 300.0 - panel.options.margin * 2.0;
        let expected = LayoutConstraint {
            min: Size::ZERO,
            max: Size::new(content_width, f32::MAX),
        };
        let recorded = seen.borrow();
        assert!(!recorded.is_empty());
        assert!(
            recorded.iter().all(|constraint| *constraint == expected),
            "full-width content measurement must use the content width, not the label lane: {recorded:?}"
        );
        let rows = &panel.sections[0].rows;
        assert_eq!(
            rows[0].bounds.height, 48.0,
            "content height must follow the full-width measurement"
        );
        assert_eq!(rows[0].control_bounds, rows[0].bounds);
        assert!(rows[1].bounds.y >= rows[0].bounds.y + rows[0].bounds.height);
        assert!(
            rows[1].bounds.y + rows[1].bounds.height + panel.options.margin
                <= measured.height + 0.01,
            "following row must remain inside the measured panel"
        );
    }

    #[test]
    fn property_panel_routes_events_to_rows() {
        let handled = Rc::new(Cell::new(false));
        let mut panel =
            PropertyPanel::new("Inspector").with_section(PropertySection::new("Clip").with_row(
                PropertyRow::new("Opacity", Box::new(ProbeWidget::new(Rc::clone(&handled)))),
            ));
        panel.layout(Rect::new(0.0, 0.0, 300.0, 200.0));
        let mut f = DummyFocus;
        let mut s = DummyShortcut;
        let mut t = DummyTooltip;
        let dispatch = |_| {};
        let mut ctx = make_event_ctx(&mut f, &mut s, &mut t, &dispatch);

        let result = panel.event(
            &UiEvent::MouseDown {
                position: Point::new(140.0, 80.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert!(handled.get());
    }

    #[test]
    fn property_section_select_action_dispatches_from_header_click() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut f = DummyFocus;
        let mut s = DummyShortcut;
        let mut t = DummyTooltip;
        let mut ctx = make_event_ctx(&mut f, &mut s, &mut t, &dispatch);
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Effect").on_select(Action::SaveProject).with_row(
                PropertyRow::new(
                    "Enabled",
                    Box::new(ConstraintRecordingWidget::new(Rc::clone(&seen))),
                ),
            ),
        );
        panel.layout(Rect::new(0.0, 0.0, 300.0, 180.0));

        let result = panel.event(
            &UiEvent::MouseDown {
                position: Point::new(20.0, 46.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert_eq!(actions.borrow().len(), 1);
        assert!(ctx.requests.repaint);
    }

    #[test]
    fn property_section_select_action_does_not_steal_child_control_clicks() {
        let handled = Rc::new(Cell::new(false));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut f = DummyFocus;
        let mut s = DummyShortcut;
        let mut t = DummyTooltip;
        let mut ctx = make_event_ctx(&mut f, &mut s, &mut t, &dispatch);
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Effect").on_select(Action::SaveProject).with_row(
                PropertyRow::new("Enabled", Box::new(ProbeWidget::new(Rc::clone(&handled)))),
            ),
        );
        panel.layout(Rect::new(0.0, 0.0, 300.0, 180.0));

        let result = panel.event(
            &UiEvent::MouseDown {
                position: Point::new(140.0, 79.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert!(handled.get());
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn property_panel_slider_row_drags_after_mouse_down() {
        let last_value = Rc::new(Cell::new(0.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut f = DummyFocus;
        let mut s = DummyShortcut;
        let mut t = DummyTooltip;
        let mut ctx = make_event_ctx(&mut f, &mut s, &mut t, &dispatch);
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Clip").with_row(PropertyRow::new(
                "Opacity",
                Box::new({
                    let last_value = Rc::clone(&last_value);
                    Slider::new(0.0, 0.0, 100.0).on_change(move |value| {
                        last_value.set(value);
                        Action::SaveProject
                    })
                }),
            )),
        );
        panel.layout(Rect::new(0.0, 0.0, 320.0, 200.0));

        let slider_point = Point::new(128.0, 79.0);
        let slider_end = Point::new(300.0, 79.0);
        let down = panel.event(
            &UiEvent::MouseDown {
                position: slider_point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        let drag = panel.event(
            &UiEvent::MouseMove { position: slider_end, modifiers: Modifiers::none() },
            &mut ctx,
        );
        let up = panel.event(
            &UiEvent::MouseUp {
                position: slider_end,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(down, EventResult::Handled);
        assert_eq!(drag, EventResult::Handled);
        assert_eq!(up, EventResult::Handled);
        assert!(
            last_value.get() > 95.0,
            "slider value was {}",
            last_value.get()
        );
        assert_eq!(
            actions.borrow().as_slice(),
            &[Action::SaveProject, Action::SaveProject]
        );
    }

    #[test]
    fn property_panel_paints_title_section_and_label() {
        let handled = Rc::new(Cell::new(false));
        let mut panel = PropertyPanel::new("Inspector")
            .with_subtitle("Selected clip")
            .with_section(PropertySection::new("Clip").with_row(PropertyRow::new(
                "Opacity",
                Box::new(ProbeWidget::new(handled)),
            )));
        panel.layout(Rect::new(0.0, 0.0, 300.0, 200.0));
        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 300.0, 200.0),
        };

        panel.paint(&mut ctx);

        let visual = PropertyPanelVisualTokens::from_theme(&theme);
        assert!(encoder.rects >= 2);
        assert!(encoder.texts.contains(&"Inspector".to_string()));
        assert!(encoder.texts.contains(&"Clip".to_string()));
        assert!(encoder.texts.contains(&"Opacity".to_string()));
        assert!(encoder.text_font_sizes.contains(&visual.title_font_size));
        assert!(encoder.text_font_sizes.contains(&visual.subtitle_font_size));
        assert!(encoder.text_font_sizes.contains(&visual.section_title_font_size));
        assert!(encoder.text_font_sizes.contains(&visual.row_label_font_size));
    }

    #[test]
    fn embedded_panel_chrome_omits_duplicate_title_and_subtitle() {
        let handled = Rc::new(Cell::new(false));
        let mut panel = PropertyPanel::new("Inspector")
            .with_subtitle("Selected clip")
            .with_embedded_panel_chrome()
            .with_section(PropertySection::new("Clip").with_row(PropertyRow::new(
                "Opacity",
                Box::new(ProbeWidget::new(handled)),
            )));
        panel.layout(Rect::new(0.0, 0.0, 300.0, 200.0));
        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 300.0, 200.0),
        };

        panel.paint(&mut ctx);

        assert!(!encoder.texts.contains(&"Inspector".to_string()));
        assert!(!encoder.texts.contains(&"Selected clip".to_string()));
        assert!(encoder.texts.contains(&"Clip".to_string()));
        assert!(encoder.texts.contains(&"Opacity".to_string()));
    }

    #[test]
    fn embedded_empty_state_paints_title_and_wrapped_description_without_form_rows() {
        let mut panel =
            PropertyPanel::new("Inspector").with_embedded_panel_chrome().with_empty_state(
                "未选择剪辑",
                "选择时间线中的剪辑、图层或效果后，可在这里调整属性。",
            );
        panel.layout(Rect::new(0.0, 0.0, 320.0, 220.0));
        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 320.0, 220.0),
        };

        panel.paint(&mut ctx);

        assert_eq!(panel.child_count(), 0);
        assert!(encoder.texts.contains(&"未选择剪辑".to_string()));
        assert!(encoder
            .texts
            .contains(&"选择时间线中的剪辑、图层或效果后，可在这里调整属性。".to_string()));
        assert_eq!(encoder.clip_pops, encoder.clips.len());
    }

    #[test]
    fn property_panel_clips_row_controls_to_form_rects() {
        let mut panel =
            PropertyPanel::new("Inspector").with_section(PropertySection::new("Clip").with_row(
                PropertyRow::new("Overflow", Box::new(OverflowPaintWidget::new())),
            ));
        panel.layout(Rect::new(0.0, 0.0, 300.0, 180.0));
        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 300.0, 180.0),
        };

        panel.paint(&mut ctx);

        let row = &panel.sections[0].rows[0];
        assert!(
            encoder.clips.contains(&row.bounds),
            "row paint should be clipped to row bounds"
        );
        assert!(
            encoder.clips.contains(&row.control_bounds),
            "control paint should be clipped to the form control bounds"
        );
        assert_eq!(encoder.clip_pops, encoder.clips.len());
    }

    #[test]
    fn selected_property_section_paints_selection_chrome() {
        let handled = Rc::new(Cell::new(false));
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Effect").selected(true).with_row(PropertyRow::new(
                "Enabled",
                Box::new(ProbeWidget::new(handled)),
            )),
        );
        panel.layout(Rect::new(0.0, 0.0, 300.0, 160.0));
        let mut encoder = RecordingEncoder::default();
        let theme = ThemePreset::Dark.build();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 300.0, 160.0),
        };

        panel.paint(&mut ctx);

        let visual = PropertyPanelVisualTokens::from_theme(&theme);
        assert_eq!(encoder.rect_colors.first(), Some(&theme.colors.card));
        assert_eq!(encoder.rect_radii.first(), Some(&visual.panel_radius));
        assert!(encoder.rect_colors.contains(&color_with_alpha(
            theme.colors.border,
            visual.section_divider_alpha
        )));
        assert!(encoder.rect_radii.contains(&visual.section_selected_radius));
        assert!(
            encoder.rects >= 3,
            "selected section should paint panel, selection ring, and section fill"
        );
        assert!(encoder.rect_colors.contains(&color_with_alpha(
            theme.colors.primary,
            visual.section_selected_alpha
        )));
    }

    #[derive(Default)]
    struct RecordingTooltip {
        state: Option<TooltipState>,
        hides: usize,
    }

    impl TooltipManager for RecordingTooltip {
        fn show(&mut self, text: String, position: Point) {
            self.state = Some(TooltipState { text, position, visible: true });
        }

        fn hide(&mut self) {
            self.state = None;
            self.hides += 1;
        }

        fn current(&self) -> Option<&TooltipState> {
            self.state.as_ref()
        }

        fn update(&mut self, _delta_ms: u64) {}
    }

    #[test]
    fn property_row_tooltips_follow_child_moves_and_hide_on_exit() {
        let handled = Rc::new(Cell::new(false));
        let mut panel = PropertyPanel::new("Inspector").with_section(
            PropertySection::new("Exposure")
                .with_row(
                    PropertyRow::new("Bypass", Box::new(ProbeWidget::new(Rc::clone(&handled))))
                        .with_tooltip("Bypass Linear Light"),
                )
                .with_row(
                    PropertyRow::new("Offset", Box::new(ProbeWidget::new(Rc::clone(&handled))))
                        .with_tooltip("Offset applies after exposure"),
                ),
        );
        panel.layout(Rect::new(0.0, 0.0, 320.0, 220.0));
        let bounds: Vec<Rect> = panel.sections[0].rows.iter().map(|row| row.bounds).collect();
        let center = |rect: Rect| Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        let first = center(bounds[0]);
        let second = center(bounds[1]);
        assert!(bounds[0].contains(first) && bounds[1].contains(second));

        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let dispatch = |_: Action| {};
        let mut tooltip = RecordingTooltip::default();
        let move_to = |position| UiEvent::MouseMove { position, modifiers: Modifiers::none() };

        {
            let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
            assert_eq!(
                panel.before_child_event(&move_to(first), &mut ctx),
                EventResult::Ignored
            );
        }
        assert_eq!(
            tooltip.current().map(|state| state.text.as_str()),
            Some("Bypass Linear Light")
        );
        assert_eq!(tooltip.hides, 0);

        // Only before_child_event visits the panel when the deepest target is a
        // row control that handles MouseMove. Switching rows replaces, rather
        // than hides, the previous row's tooltip.
        {
            let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
            assert_eq!(
                panel.before_child_event(&move_to(second), &mut ctx),
                EventResult::Ignored
            );
        }
        assert_eq!(
            tooltip.current().map(|state| state.text.as_str()),
            Some("Offset applies after exposure")
        );
        assert_eq!(tooltip.hides, 1);

        // The router forwards this same outside position to the old row's
        // ancestors when the pointer leaves for a non-descendant widget.
        {
            let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
            assert_eq!(
                panel.before_child_event(&move_to(Point::new(900.0, 900.0)), &mut ctx),
                EventResult::Ignored
            );
        }
        assert!(tooltip.current().is_none());
        assert_eq!(tooltip.hides, 2);
    }
}
