//! GPU-backed Program Output video scopes surface.

use crate::{Dropdown, MenuItem};
use mondrian_core::{
    Color, ColorSpace, ProgramScopeScale, ProgramScopesTap, ProgramSignalColorimetry,
    SignalMonitoringSettings, WaveformMode,
};
use mondrian_editor_state::Action;
use mondrian_ui_core::types::{LayoutConstraint, MouseButton, Point, Rect, Size, WidgetId};
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use serde::{Deserialize, Serialize};

const TOOLBAR_HEIGHT: f32 = 28.0;
const SCOPE_CONTROLS: [ScopeControl; 3] = [
    ScopeControl::Waveform,
    ScopeControl::Scale,
    ScopeControl::Layout,
];

/// Independent scope-pane layout selected by the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum VideoScopesLayout {
    /// Large waveform above histogram and vectorscope.
    #[default]
    Overview,
    /// Equal three-column scope panes.
    Grid,
    /// Dedicated waveform pane.
    Waveform,
    /// Dedicated RGB histogram pane.
    Histogram,
    /// Dedicated vectorscope pane.
    Vectorscope,
}

impl VideoScopesLayout {
    /// Cycle through the bounded product layouts.
    pub const fn next(self) -> Self {
        match self {
            Self::Overview => Self::Grid,
            Self::Grid => Self::Waveform,
            Self::Waveform => Self::Histogram,
            Self::Histogram => Self::Vectorscope,
            Self::Vectorscope => Self::Overview,
        }
    }
}

/// Machine-local professional scopes controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoScopesSettings {
    pub waveform_mode: WaveformMode,
    pub scale: ProgramScopeScale,
    pub tap: ProgramScopesTap,
    pub layout: VideoScopesLayout,
    pub show_skin_tone_line: bool,
    pub show_color_targets: bool,
    /// Viewer-picture warnings configured beside the signal-analysis controls.
    #[serde(default)]
    pub monitoring: SignalMonitoringSettings,
}

impl Default for VideoScopesSettings {
    fn default() -> Self {
        Self {
            waveform_mode: WaveformMode::Luma,
            scale: ProgramScopeScale::Ire,
            tap: ProgramScopesTap::ProgramOutput,
            layout: VideoScopesLayout::Overview,
            show_skin_tone_line: true,
            show_color_targets: true,
            monitoring: SignalMonitoringSettings::default(),
        }
    }
}

impl VideoScopesSettings {
    /// Identity of analysis work; presentation-only layout/guides are excluded.
    pub const fn analysis_identity(self) -> (WaveformMode, ProgramScopeScale, ProgramScopesTap) {
        (self.waveform_mode, self.scale, self.tap)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Waveform,
    Histogram,
    Vectorscope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeControl {
    Waveform,
    Scale,
    Tap,
    Skin,
    Targets,
    FalseColor,
    Zebra,
    Gamut,
    Layout,
}

/// Stable renderer-registry keys for one coherent scope texture set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoScopesTextureSet {
    /// RGB histogram texture key.
    pub histogram: String,
    /// Luma/RGB waveform texture key.
    pub waveform: String,
    /// Vectorscope texture key.
    pub vectorscope: String,
}

impl VideoScopesTextureSet {
    /// Construct a texture set when every registry key is non-empty.
    pub fn new(
        histogram: impl Into<String>,
        waveform: impl Into<String>,
        vectorscope: impl Into<String>,
    ) -> Option<Self> {
        let set = Self {
            histogram: histogram.into(),
            waveform: waveform.into(),
            vectorscope: vectorscope.into(),
        };
        (!set.histogram.is_empty() && !set.waveform.is_empty() && !set.vectorscope.is_empty())
            .then_some(set)
    }
}

/// Responsive waveform, histogram, and vectorscope presentation surface.
pub struct VideoScopesSurface {
    id: WidgetId,
    bounds: Rect,
    textures: Option<VideoScopesTextureSet>,
    waiting_label: String,
    settings: VideoScopesSettings,
    signal_color_space: ColorSpace,
    on_settings_changed: Option<Box<dyn Fn(VideoScopesSettings) -> Action>>,
    options: Dropdown,
    labels: std::collections::BTreeMap<&'static str, String>,
    controls: Vec<(ScopeControl, Rect)>,
    hovered_control: Option<ScopeControl>,
    pressed_control: Option<ScopeControl>,
}

impl VideoScopesSurface {
    /// Create an empty surface that shows a waiting state until GPU textures arrive.
    pub fn new() -> Self {
        let mut surface = Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            textures: None,
            waiting_label: "Waiting for signal".into(),
            settings: VideoScopesSettings::default(),
            signal_color_space: ColorSpace::Rec709,
            on_settings_changed: None,
            options: Dropdown::new("More", Vec::new()).with_compact_trigger(),
            labels: Default::default(),
            controls: Vec::new(),
            hovered_control: None,
            pressed_control: None,
        };
        surface.rebuild_options();
        surface
    }

    /// Set the localized empty state shown until a scope frame is available.
    pub fn with_waiting_label(mut self, label: String) -> Self {
        self.waiting_label = label;
        self
    }

    /// Attach the current coherent GPU texture set.
    pub fn with_textures(mut self, textures: VideoScopesTextureSet) -> Self {
        self.textures = Some(textures);
        self
    }

    /// Replace the current texture set during the narrow playback refresh path.
    pub fn set_textures(&mut self, textures: Option<VideoScopesTextureSet>) {
        self.textures = textures;
    }

    /// Apply the complete machine-local scope presentation contract.
    pub fn with_settings(
        mut self,
        settings: VideoScopesSettings,
        signal_color_space: ColorSpace,
    ) -> Self {
        self.set_settings(settings, signal_color_space);
        self
    }

    /// Replace settings during the narrow shell refresh path.
    pub fn set_settings(&mut self, settings: VideoScopesSettings, signal_color_space: ColorSpace) {
        if self.settings == settings && self.signal_color_space == signal_color_space {
            return;
        }
        self.settings = settings;
        self.signal_color_space = signal_color_space;
        self.rebuild_options();
        self.layout(self.bounds);
    }

    /// Supply translations once for the scope toolbar and its secondary menu.
    pub fn with_tool_labels(mut self, translate: impl Fn(&str) -> String) -> Self {
        for id in [
            "scopes-more",
            "scopes-luma",
            "scopes-overview",
            "scopes-grid",
            "scopes-waveform",
            "scopes-histogram",
            "scopes-vector",
            "scopes-monitor",
            "scopes-skin",
            "scopes-targets",
            "scopes-false-color",
            "scopes-zebra",
            "scopes-gamut",
        ] {
            self.labels.insert(id, translate(id));
        }
        self.rebuild_options();
        self
    }

    fn label(&self, id: &str, fallback: &'static str) -> &str {
        self.labels.get(id).map_or(fallback, String::as_str)
    }

    fn rebuild_options(&mut self) {
        let toggle = |control, checked| {
            let action =
                self.on_settings_changed.as_ref().map(|map| map(self.changed_settings(control)));
            MenuItem::new(self.control_label(control), action).checked(checked)
        };
        let settings = self.settings;
        let items = vec![
            toggle(
                ScopeControl::Tap,
                settings.tap == ProgramScopesTap::MonitorOutput,
            ),
            MenuItem::separator(),
            toggle(ScopeControl::Skin, settings.show_skin_tone_line),
            toggle(ScopeControl::Targets, settings.show_color_targets),
            MenuItem::separator(),
            toggle(ScopeControl::FalseColor, settings.monitoring.false_color),
            toggle(ScopeControl::Zebra, settings.monitoring.zebra),
            toggle(ScopeControl::Gamut, settings.monitoring.gamut_alarm),
        ];
        self.options.set_model(self.label("scopes-more", "More").to_owned(), items);
    }

    /// Build app-owned actions for the scope controls. The mapper must be side-effect free.
    pub fn on_settings_changed(
        mut self,
        mapper: impl Fn(VideoScopesSettings) -> Action + 'static,
    ) -> Self {
        self.on_settings_changed = Some(Box::new(mapper));
        self.rebuild_options();
        self
    }

    fn toolbar_rect(&self) -> Rect {
        let height = self
            .toolbar_controls()
            .iter()
            .map(|(_, rect)| rect.y + rect.height - self.bounds.y)
            .fold(0.0, f32::max);
        Rect::new(self.bounds.x, self.bounds.y, self.bounds.width, height)
    }

    fn toolbar_controls(&self) -> &[(ScopeControl, Rect)] {
        &self.controls
    }

    fn layout_toolbar(&self) -> Vec<(ScopeControl, Rect)> {
        if self.bounds.width <= 0.0 {
            return Vec::new();
        }
        let theme = mondrian_ui_theme::current_theme();
        let font_size = theme.typography.small.font_size;
        let padding = theme.spacing.sm;
        let available = (self.bounds.width
            - self.options.measure(LayoutConstraint::LOOSE).width
            - 2.0 * theme.spacing.sm)
            .max(0.0);
        let mut controls = Vec::with_capacity(SCOPE_CONTROLS.len());
        let mut x = 0.0;
        let mut y = 0.0;
        let mut row_height = 0.0;
        for control in SCOPE_CONTROLS {
            let label = self.control_label(control);
            let (label_width, _) = crate::text_metrics::measure_single_line(label, font_size);
            let width = (label_width.ceil() + padding * 2.0).min(available);
            let (_, label_height) = crate::text_metrics::measure_text_box(
                label,
                font_size,
                (width - padding * 2.0).max(1.0),
            );
            let height = TOOLBAR_HEIGHT.max(label_height.ceil() + 12.0);
            if x > 0.0 && x + width > available {
                x = 0.0;
                y += row_height;
                row_height = 0.0;
            }
            controls.push((
                control,
                Rect::new(
                    self.bounds.x + theme.spacing.sm + x,
                    self.bounds.y + y,
                    width,
                    height,
                ),
            ));
            x += width;
            row_height = row_height.max(height);
        }
        controls
    }

    fn control_at(&self, point: Point) -> Option<ScopeControl> {
        if !self.bounds.contains(point) {
            return None;
        }
        self.toolbar_controls()
            .iter()
            .copied()
            .find_map(|(control, rect)| rect.contains(point).then_some(control))
    }

    fn changed_settings(&self, control: ScopeControl) -> VideoScopesSettings {
        let mut settings = self.settings;
        match control {
            ScopeControl::Waveform => {
                settings.waveform_mode = match settings.waveform_mode {
                    WaveformMode::Luma => WaveformMode::RgbParade,
                    WaveformMode::RgbParade => WaveformMode::Luma,
                };
            }
            ScopeControl::Scale => settings.scale = settings.scale.next(),
            ScopeControl::Tap => {
                settings.tap = match settings.tap {
                    ProgramScopesTap::ProgramOutput => ProgramScopesTap::MonitorOutput,
                    ProgramScopesTap::MonitorOutput => ProgramScopesTap::ProgramOutput,
                };
            }
            ScopeControl::Skin => settings.show_skin_tone_line = !settings.show_skin_tone_line,
            ScopeControl::Targets => settings.show_color_targets = !settings.show_color_targets,
            ScopeControl::FalseColor => {
                settings.monitoring.false_color = !settings.monitoring.false_color;
            }
            ScopeControl::Zebra => {
                if !settings.monitoring.zebra {
                    settings.monitoring.zebra = true;
                    settings.monitoring.zebra_lower_per_mille = 900;
                    settings.monitoring.zebra_upper_per_mille = 1_000;
                } else {
                    match (
                        settings.monitoring.zebra_lower_per_mille,
                        settings.monitoring.zebra_upper_per_mille,
                    ) {
                        (900, 1_000) => {
                            settings.monitoring.zebra_lower_per_mille = 700;
                            settings.monitoring.zebra_upper_per_mille = 800;
                        }
                        (700, 800) => {
                            settings.monitoring.zebra_lower_per_mille = 800;
                            settings.monitoring.zebra_upper_per_mille = 900;
                        }
                        _ => settings.monitoring.zebra = false,
                    }
                }
            }
            ScopeControl::Gamut => {
                settings.monitoring.gamut_alarm = !settings.monitoring.gamut_alarm;
            }
            ScopeControl::Layout => settings.layout = settings.layout.next(),
        }
        settings
    }

    fn scope_rects(&self, gap: f32) -> Vec<(ScopeKind, Rect)> {
        let toolbar_height = self.toolbar_rect().height;
        let width = self.bounds.width - gap * 2.0;
        let height = self.bounds.height - toolbar_height - gap * 2.0;
        if width <= 0.0 || height <= 0.0 {
            return Vec::new();
        }
        let content = Rect::new(
            self.bounds.x + gap,
            self.bounds.y + toolbar_height + gap,
            width,
            height,
        );
        if self.settings.layout == VideoScopesLayout::Waveform {
            return vec![(ScopeKind::Waveform, content)];
        }
        if self.settings.layout == VideoScopesLayout::Histogram {
            return vec![(ScopeKind::Histogram, content)];
        }
        if self.settings.layout == VideoScopesLayout::Vectorscope {
            return vec![(ScopeKind::Vectorscope, content)];
        }
        if self.settings.layout == VideoScopesLayout::Grid {
            if content.width <= gap * 2.0 {
                return Vec::new();
            }
            let width = (content.width - gap * 2.0) / 3.0;
            return [
                ScopeKind::Waveform,
                ScopeKind::Histogram,
                ScopeKind::Vectorscope,
            ]
            .into_iter()
            .enumerate()
            .map(|(index, kind)| {
                (
                    kind,
                    Rect::new(
                        content.x + index as f32 * (width + gap),
                        content.y,
                        width,
                        content.height,
                    ),
                )
            })
            .collect();
        }
        if content.height <= gap || content.width <= gap {
            return Vec::new();
        }
        let waveform_height = (content.height - gap) * 0.6;
        let lower_height = content.height - waveform_height - gap;
        let lower_width = (content.width - gap) * 0.5;
        let waveform = Rect::new(content.x, content.y, content.width, waveform_height);
        let histogram = Rect::new(
            content.x,
            content.y + waveform_height + gap,
            lower_width,
            lower_height,
        );
        let vectorscope = Rect::new(
            content.x + lower_width + gap,
            histogram.y,
            content.width - lower_width - gap,
            lower_height,
        );
        vec![
            (ScopeKind::Waveform, waveform),
            (ScopeKind::Histogram, histogram),
            (ScopeKind::Vectorscope, vectorscope),
        ]
    }

    fn control_label(&self, control: ScopeControl) -> &str {
        match control {
            ScopeControl::Waveform => match self.settings.waveform_mode {
                WaveformMode::Luma => self.label("scopes-luma", "Luma"),
                WaveformMode::RgbParade => "RGB Parade",
            },
            ScopeControl::Scale => match self.settings.scale {
                ProgramScopeScale::Ire => "IRE",
                ProgramScopeScale::Nits100 => "100 nits",
                ProgramScopeScale::Nits1000 => "1K nits",
                ProgramScopeScale::Nits4000 => "4K nits",
                ProgramScopeScale::Nits10000 => "10K nits",
            },
            ScopeControl::Tap => self.label("scopes-monitor", "Monitor output"),
            ScopeControl::Skin => self.label("scopes-skin", "Skin tone line"),
            ScopeControl::Targets => self.label("scopes-targets", "Color targets"),
            ScopeControl::FalseColor => self.label("scopes-false-color", "False color"),
            ScopeControl::Gamut => self.label("scopes-gamut", "Gamut warning"),
            ScopeControl::Zebra => {
                if self.settings.monitoring.zebra {
                    match self.settings.monitoring.zebra_lower_per_mille {
                        700 => "Zebra 70–80%",
                        800 => "Zebra 80–90%",
                        _ => "Zebra 90–100%",
                    }
                } else {
                    self.label("scopes-zebra", "Zebra")
                }
            }
            ScopeControl::Layout => match self.settings.layout {
                VideoScopesLayout::Overview => self.label("scopes-overview", "Overview"),
                VideoScopesLayout::Grid => self.label("scopes-grid", "Grid"),
                VideoScopesLayout::Waveform => self.label("scopes-waveform", "Waveform"),
                VideoScopesLayout::Histogram => self.label("scopes-histogram", "Histogram"),
                VideoScopesLayout::Vectorscope => self.label("scopes-vector", "Vector"),
            },
        }
    }

    fn paint_waveform_guides(&self, ctx: &mut PaintContext<'_>, rect: Rect) {
        let labels = match self.settings.scale {
            ProgramScopeScale::Ire => ["100 IRE", "50", "0 IRE"],
            ProgramScopeScale::Nits100 => ["100 nits", "50", "0"],
            ProgramScopeScale::Nits1000 => ["1000 nits", "500", "0"],
            ProgramScopeScale::Nits4000 => ["4000 nits", "2000", "0"],
            ProgramScopeScale::Nits10000 => ["10000 nits", "5000", "0"],
        };
        for (index, label) in labels.into_iter().enumerate() {
            let y = rect.y + rect.height * index as f32 * 0.5;
            ctx.encoder.draw_line(
                Point::new(rect.x, y),
                Point::new(rect.x + rect.width, y),
                ctx.theme.spacing.border_standard,
                ctx.theme.colors.border,
            );
            ctx.encoder.draw_text_box(
                label,
                ctx.theme.typography.small.font_size,
                Point::new(rect.x + 4.0, (y + 2.0).min(rect.y + rect.height - 12.0)),
                (rect.width - 8.0).max(1.0),
                ctx.theme.colors.text_tertiary,
            );
        }
    }

    fn paint_vectorscope_guides(&self, ctx: &mut PaintContext<'_>, rect: Rect) {
        let center = Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        let radius_x = rect.width * 0.46;
        let radius_y = rect.height * 0.46;
        let Ok(colorimetry) = ProgramSignalColorimetry::for_color_space(self.signal_color_space)
        else {
            return;
        };
        let map = |rgb: [f32; 3]| {
            let (u, v) = colorimetry.vectorscope_uv(rgb);
            Point::new(center.x + u * radius_x * 2.0, center.y - v * radius_y * 2.0)
        };
        if self.settings.show_skin_tone_line {
            ctx.encoder.draw_line(
                center,
                map([0.75, 0.57, 0.48]),
                ctx.theme.spacing.border_standard,
                ctx.theme.colors.warning,
            );
        }
        if self.settings.show_color_targets {
            for rgb in [
                [0.75, 0.0, 0.0],
                [0.75, 0.75, 0.0],
                [0.0, 0.75, 0.0],
                [0.0, 0.75, 0.75],
                [0.0, 0.0, 0.75],
                [0.75, 0.0, 0.75],
            ] {
                let point = map(rgb);
                let size = 5.0;
                let color = Color { r: rgb[0], g: rgb[1], b: rgb[2], a: 1.0 };
                ctx.encoder.draw_rect(
                    Rect::new(point.x - size, point.y - size, size * 2.0, size * 2.0),
                    color,
                    1.0,
                );
            }
        }
    }
}

impl Default for VideoScopesSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for VideoScopesSurface {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(Size::new(320.0, 240.0))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.controls = self.layout_toolbar();
        let gap = mondrian_ui_theme::current_theme().spacing.sm;
        let width = self
            .options
            .measure(LayoutConstraint::LOOSE)
            .width
            .min((bounds.width - gap * 2.0).max(0.0));
        self.options.layout(Rect::new(
            bounds.x + bounds.width - gap - width,
            bounds.y,
            width,
            TOOLBAR_HEIGHT.min(bounds.height),
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext<'_>) -> EventResult {
        if self.options.event(event, ctx) == EventResult::Handled {
            return EventResult::Handled;
        }
        match event {
            UiEvent::MouseMove { position, .. } => {
                let hovered = self.control_at(*position);
                if hovered != self.hovered_control {
                    self.hovered_control = hovered;
                    ctx.request_repaint();
                }
                EventResult::Ignored
            }
            UiEvent::MouseDown { position, button: MouseButton::Left, .. } => {
                self.pressed_control = self.control_at(*position);
                if self.pressed_control.is_some() {
                    ctx.request_repaint();
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. } => {
                let pressed = self.pressed_control.take();
                let released = self.control_at(*position);
                if let Some(control) = pressed {
                    if released == Some(control) {
                        let settings = self.changed_settings(control);
                        if let Some(mapper) = &self.on_settings_changed {
                            (ctx.dispatch)(mapper(settings));
                        }
                    }
                    ctx.request_repaint();
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            UiEvent::FocusLost => {
                let handled = self.pressed_control.take().is_some();
                if self.hovered_control.take().is_some() || handled {
                    ctx.request_repaint();
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            _ => EventResult::Ignored,
        }
    }

    fn paint(&self, ctx: &mut PaintContext<'_>) {
        let gap = ctx.theme.spacing.sm;
        ctx.encoder.draw_rect(self.bounds, ctx.theme.colors.card, 0.0);
        let colors = &ctx.theme.colors;
        let padding = gap;
        ctx.push_clip(self.bounds);
        for &(control, rect) in self.toolbar_controls() {
            if rect.y >= self.bounds.y + self.bounds.height {
                break;
            }
            let (mut fill, text) = crate::paint::tool_colors(
                colors,
                true,
                self.hovered_control == Some(control),
                false,
            );
            if self.pressed_control == Some(control) {
                fill = colors.border_strong;
            } else if self.hovered_control != Some(control) {
                fill = colors.card;
            }
            ctx.encoder.draw_rect(
                rect.inset(
                    ctx.theme.spacing.border_emphasis,
                    ctx.theme.spacing.border_emphasis,
                ),
                fill,
                ctx.theme.spacing.radius_sm,
            );
            ctx.encoder.draw_text_box(
                self.control_label(control),
                ctx.theme.typography.small.font_size,
                Point::new(rect.x + padding, rect.y + gap),
                (rect.width - padding * 2.0).max(1.0),
                text,
            );
        }
        self.options.paint(ctx);
        ctx.pop_clip();
        let rects = self.scope_rects(gap);
        if let Some(textures) = &self.textures {
            let uv = Rect::new(0.0, 0.0, 1.0, 1.0);
            for (kind, rect) in &rects {
                ctx.encoder
                    .draw_rect(*rect, ctx.theme.colors.canvas, ctx.theme.spacing.radius_sm);
                let key = match kind {
                    ScopeKind::Waveform => &textures.waveform,
                    ScopeKind::Histogram => &textures.histogram,
                    ScopeKind::Vectorscope => &textures.vectorscope,
                };
                ctx.encoder.draw_external_texture(key, *rect, uv, Color::WHITE);
            }
        } else {
            if rects.is_empty() {
                return;
            }
            let top = self.toolbar_rect().height + gap;
            let first = Rect::new(
                self.bounds.x + gap,
                self.bounds.y + top,
                self.bounds.width - 2.0 * gap,
                self.bounds.height - top - gap,
            );
            let style = &ctx.theme.typography.small;
            let (w, h) =
                crate::text_metrics::measure_single_line(&self.waiting_label, style.font_size);
            if first.width >= w + 2.0 * gap && first.height >= h {
                ctx.encoder.draw_text(
                    &self.waiting_label,
                    style.font_size,
                    Point::new(first.center().x - w * 0.5, first.center().y - h * 0.5),
                    ctx.theme.colors.text_tertiary,
                );
            }
            return;
        }
        for (kind, rect) in rects {
            match kind {
                ScopeKind::Waveform => self.paint_waveform_guides(ctx, rect),
                ScopeKind::Vectorscope => self.paint_vectorscope_guides(ctx, rect),
                ScopeKind::Histogram => {}
            }
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn child_count(&self) -> usize {
        1
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        (index == 0).then_some(&self.options as &dyn Widget)
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        (index == 0).then_some(&mut self.options as &mut dyn Widget)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{make_event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_ui_core::types::Modifiers;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn texture_set_rejects_partial_registry_identity() {
        assert!(VideoScopesTextureSet::new("hist", "wave", "vector").is_some());
        assert!(VideoScopesTextureSet::new("hist", "", "vector").is_none());
    }

    #[test]
    fn responsive_layout_keeps_all_scope_regions_inside_bounds() {
        let mut surface = VideoScopesSurface::new();
        surface.layout(Rect::new(10.0, 20.0, 500.0, 300.0));
        for (_, rect) in surface.scope_rects(8.0) {
            assert!(surface.bounds.contains(Point::new(rect.x, rect.y)));
            assert!(surface.bounds.contains(Point::new(
                rect.x + rect.width - f32::EPSILON,
                rect.y + rect.height - f32::EPSILON,
            )));
        }
    }

    #[test]
    fn every_independent_layout_stays_inside_the_scopes_surface() {
        for layout in [
            VideoScopesLayout::Overview,
            VideoScopesLayout::Grid,
            VideoScopesLayout::Waveform,
            VideoScopesLayout::Histogram,
            VideoScopesLayout::Vectorscope,
        ] {
            let mut surface = VideoScopesSurface::new().with_settings(
                VideoScopesSettings { layout, ..VideoScopesSettings::default() },
                ColorSpace::Rec709,
            );
            surface.layout(Rect::new(10.0, 20.0, 500.0, 300.0));
            let rects = surface.scope_rects(8.0);
            let expected = if matches!(
                layout,
                VideoScopesLayout::Overview | VideoScopesLayout::Grid
            ) {
                3
            } else {
                1
            };
            assert_eq!(rects.len(), expected);
            for (_, rect) in rects {
                assert!(surface.bounds.contains(Point::new(rect.x, rect.y)));
                assert!(surface.bounds.contains(Point::new(
                    rect.x + rect.width - f32::EPSILON,
                    rect.y + rect.height - f32::EPSILON,
                )));
            }
        }
    }

    #[test]
    fn presentation_guides_do_not_invalidate_scope_analysis() {
        let baseline = VideoScopesSettings::default();
        let presentation_only = VideoScopesSettings {
            layout: VideoScopesLayout::Vectorscope,
            show_skin_tone_line: false,
            show_color_targets: false,
            ..baseline
        };
        assert_eq!(
            baseline.analysis_identity(),
            presentation_only.analysis_identity()
        );

        let surface = VideoScopesSurface::new();
        assert_ne!(
            surface.changed_settings(ScopeControl::Waveform).analysis_identity(),
            baseline.analysis_identity()
        );
        assert_ne!(
            surface.changed_settings(ScopeControl::Scale).analysis_identity(),
            baseline.analysis_identity()
        );
        assert_ne!(
            surface.changed_settings(ScopeControl::Tap).analysis_identity(),
            baseline.analysis_identity()
        );
    }

    #[test]
    fn toolbar_click_emits_the_complete_changed_settings_contract() {
        let observed = Rc::new(RefCell::new(None));
        let callback_observed = Rc::clone(&observed);
        let mut surface = VideoScopesSurface::new().on_settings_changed(move |settings| {
            *callback_observed.borrow_mut() = Some(settings);
            Action::Play
        });
        surface.layout(Rect::new(0.0, 0.0, 600.0, 300.0));
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let dispatched = RefCell::new(Vec::new());
        let dispatch = |action| dispatched.borrow_mut().push(action);
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let scale_rect = surface
            .toolbar_controls()
            .iter()
            .find(|(control, _)| *control == ScopeControl::Scale)
            .expect("scale control")
            .1;
        let scale_control = Point::new(
            scale_rect.x + scale_rect.width * 0.5,
            scale_rect.y + scale_rect.height * 0.5,
        );

        assert_eq!(
            surface.event(
                &UiEvent::MouseDown {
                    position: scale_control,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            surface.event(
                &UiEvent::MouseUp {
                    position: scale_control,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        let settings = observed.borrow().expect("settings callback");
        assert_eq!(settings.scale, ProgramScopeScale::Nits100);
        assert_eq!(settings.waveform_mode, WaveformMode::Luma);
        assert_eq!(settings.tap, ProgramScopesTap::ProgramOutput);
        assert_eq!(dispatched.borrow().as_slice(), &[Action::Play]);
    }

    #[test]
    fn painted_toolbar_labels_match_their_click_targets() {
        let mut surface = VideoScopesSurface::new();
        surface.layout(Rect::new(0.0, 0.0, 900.0, 300.0));
        let theme = mondrian_ui_theme::ThemePreset::Dark.build();
        let mut encoder = crate::test_utils::RecordingEncoder::default();
        surface.paint(&mut PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: surface.bounds,
        });
        let labels: Vec<_> =
            encoder.texts.iter().filter(|text| text.position.y < TOOLBAR_HEIGHT).collect();
        assert_eq!(labels.len(), SCOPE_CONTROLS.len() + 1);
        assert_eq!(
            surface.options.items().iter().filter(|item| !item.is_separator()).count(),
            6
        );
        for label in labels.into_iter().take(SCOPE_CONTROLS.len()) {
            let control = surface.control_at(label.position).expect("toolbar click target");
            assert_eq!(label.text, surface.control_label(control));
        }
    }

    #[test]
    fn narrow_toolbar_preserves_complete_labels_and_analysis_region() {
        let theme = mondrian_ui_theme::current_theme();
        let demanding = VideoScopesSettings {
            waveform_mode: WaveformMode::RgbParade,
            scale: ProgramScopeScale::Nits10000,
            tap: ProgramScopesTap::MonitorOutput,
            layout: VideoScopesLayout::Vectorscope,
            monitoring: SignalMonitoringSettings {
                false_color: true,
                zebra: true,
                gamut_alarm: true,
                ..SignalMonitoringSettings::default()
            },
            ..VideoScopesSettings::default()
        };
        for width in [320.0, 450.0] {
            for settings in [VideoScopesSettings::default(), demanding] {
                let mut surface =
                    VideoScopesSurface::new().with_settings(settings, ColorSpace::Rec709);
                surface.layout(Rect::new(10.0, 20.0, width, 300.0));
                let mut encoder = crate::test_utils::RecordingEncoder::default();
                surface.paint(&mut PaintContext {
                    pixels_per_point: 1.0,
                    encoder: &mut encoder,
                    theme: &theme,
                    clip_rect: surface.bounds,
                });
                for label in encoder.texts.iter().take(SCOPE_CONTROLS.len()) {
                    let (text_width, text_height) = crate::text_metrics::measure_single_line(
                        &label.text,
                        theme.typography.small.font_size,
                    );
                    assert!(
                        text_width <= label.max_width.expect("label text box"),
                        "{width}-point panel wraps {} inside a too-small control",
                        label.text
                    );
                    let control = surface.control_at(label.position).expect("label target");
                    assert_eq!(surface.control_label(control), label.text);
                    assert_eq!(
                        surface.control_at(Point::new(
                            label.position.x + text_width - 0.5,
                            label.position.y + text_height * 0.5,
                        )),
                        Some(control),
                        "the entire label must belong to its painted control"
                    );
                    assert!(
                        label.position.y + text_height
                            <= surface.toolbar_rect().y + surface.toolbar_rect().height
                    );
                }
                for (_, rect) in surface.scope_rects(theme.spacing.sm) {
                    assert!(rect.y >= surface.toolbar_rect().y + surface.toolbar_rect().height);
                }
            }
        }
    }

    #[test]
    fn wrapped_toolbar_dispatches_the_last_visible_control() {
        let observed = Rc::new(RefCell::new(None));
        let callback_observed = Rc::clone(&observed);
        let mut surface = VideoScopesSurface::new().on_settings_changed(move |settings| {
            *callback_observed.borrow_mut() = Some(settings);
            Action::Play
        });
        // Native font metrics differ. Size the first row to the first two
        // real controls so the last one has to wrap on every platform.
        surface.layout(Rect::new(10.0, 20.0, 1024.0, 300.0));
        let width = surface
            .toolbar_controls()
            .iter()
            .take(2)
            .map(|(_, rect)| rect.width)
            .sum::<f32>()
            + surface.options.measure(LayoutConstraint::LOOSE).width
            + 2.0 * mondrian_ui_theme::current_theme().spacing.sm;
        surface.layout(Rect::new(10.0, 20.0, width, 300.0));
        let (_, rect) = surface.toolbar_controls().last().copied().expect("layout control");
        assert!(rect.y >= surface.bounds.y + TOOLBAR_HEIGHT);
        assert!(rect.y + rect.height <= surface.bounds.y + surface.bounds.height);
        let position = Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let dispatch = |_| {};
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        for event in [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            assert_eq!(surface.event(&event, &mut ctx), EventResult::Handled);
        }
        let changed = observed.borrow().expect("wrapped control callback");
        assert_eq!(changed.layout, VideoScopesLayout::Grid);
        assert_eq!(
            changed.analysis_identity(),
            surface.settings.analysis_identity()
        );
    }

    #[test]
    fn toolbar_exhausting_panel_height_does_not_paint_analysis_over_controls() {
        for textures in [None, VideoScopesTextureSet::new("hist", "wave", "vector")] {
            let mut surface = VideoScopesSurface::new();
            surface.set_textures(textures);
            surface.layout(Rect::new(10.0, 20.0, 320.0, TOOLBAR_HEIGHT));
            let theme = mondrian_ui_theme::current_theme();
            assert!(surface.scope_rects(theme.spacing.sm).is_empty());
            assert_eq!(
                surface.control_at(Point::new(
                    20.0,
                    surface.bounds.y + surface.bounds.height + 1.0
                )),
                None
            );
            let mut encoder = crate::test_utils::RecordingEncoder::default();
            surface.paint(&mut PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: surface.bounds,
            });
            let visible: Vec<_> = surface
                .toolbar_controls()
                .iter()
                .filter(|(_, rect)| rect.y < surface.bounds.y + surface.bounds.height)
                .collect();
            assert!(!visible.is_empty());
            assert_eq!(encoder.texts.len(), visible.len() + 1);
            assert!(encoder.rects.len() > visible.len());
            assert_eq!(encoder.rects[0], surface.bounds);
            for (index, &(control, target)) in visible.into_iter().enumerate() {
                assert_eq!(encoder.texts[index].text, surface.control_label(control));
                let button = encoder.rects[index + 1];
                assert_eq!(button.intersection(&target), button);
                assert_eq!(button.intersection(&surface.bounds), button);
            }
            assert!(encoder.texts.iter().all(|label| label.text != surface.waiting_label));
        }
    }

    #[test]
    fn monitoring_controls_are_machine_local_and_zebra_cycles_bounded_presets() {
        let surface = VideoScopesSurface::new();
        let false_color = surface.changed_settings(ScopeControl::FalseColor);
        assert!(false_color.monitoring.false_color);
        assert_eq!(
            false_color.analysis_identity(),
            VideoScopesSettings::default().analysis_identity()
        );

        let zebra_90 = surface.changed_settings(ScopeControl::Zebra);
        assert!(zebra_90.monitoring.zebra);
        assert_eq!(zebra_90.monitoring.zebra_lower_per_mille, 900);
        let surface = VideoScopesSurface::new().with_settings(zebra_90, ColorSpace::Rec709);
        let zebra_70 = surface.changed_settings(ScopeControl::Zebra);
        assert_eq!(zebra_70.monitoring.zebra_lower_per_mille, 700);
        assert_eq!(zebra_70.monitoring.zebra_upper_per_mille, 800);
        let surface = VideoScopesSurface::new().with_settings(zebra_70, ColorSpace::Rec709);
        let zebra_80 = surface.changed_settings(ScopeControl::Zebra);
        assert_eq!(zebra_80.monitoring.zebra_lower_per_mille, 800);
        assert_eq!(zebra_80.monitoring.zebra_upper_per_mille, 900);
        let surface = VideoScopesSurface::new().with_settings(zebra_80, ColorSpace::Rec709);
        let zebra_off = surface.changed_settings(ScopeControl::Zebra);
        assert!(!zebra_off.monitoring.zebra);
        let surface = VideoScopesSurface::new().with_settings(zebra_off, ColorSpace::Rec709);
        let zebra_restart = surface.changed_settings(ScopeControl::Zebra);
        assert_eq!(zebra_restart.monitoring.zebra_lower_per_mille, 900);
        assert_eq!(zebra_restart.monitoring.zebra_upper_per_mille, 1_000);
    }
}
