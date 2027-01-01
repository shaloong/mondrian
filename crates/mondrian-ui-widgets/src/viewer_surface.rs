//! Domain-light viewer surface for editor preview panels.
//!
//! The widget paints preview chrome, aspect-ratio fitting, an optional preview
//! frame, safe-area guides, and status metadata. App/runtime layers own preview
//! decoding/rendering and pass already-renderable frame references across this
//! domain-light boundary.

mod brush_input;
mod clip_transform;
pub mod correspondence;
mod mask_selection;
mod model;
mod paint;
mod power_window;

use brush_input::BrushInput;
pub use brush_input::{ViewerRepairGuide, ViewerRepairOverlay};
use clip_transform::ClipTransformEditor;
pub use clip_transform::{ViewerClipTransform, ViewerClipTransformEdit};
pub use mask_selection::ViewerMaskSelectionMode;
use power_window::PowerWindowEditor;
pub use power_window::{
    ViewerMaskOverlayStyle, ViewerPowerWindow, ViewerPowerWindowBezierPoint, ViewerPowerWindowShape,
};

use mondrian_core::{Color, SampleAspectRatio};
use mondrian_editor_state::Action;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{
    AccessibilityNode, AccessibilityRole, AccessibilityState, AccessibilityValue,
    AccessibilityVirtualNode, EventContext, PaintContext,
};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_theme::{current_theme, Theme};
use std::cell::Cell;
use std::sync::Arc;

use crate::menu::{paint_menu_checkmark, MenuVisualTokens};
#[allow(unused_imports)]
use crate::paint::{
    centered_text_origin_y, color_with_alpha, horizontal_stroke_rect, mix_color, paint_focus_ring,
    soft_border, vertical_stroke_rect,
};
use crate::text_metrics::{measure_single_line, measure_text_box};
use crate::{RasterImage, VectorIcon};

use self::model as viewer_model;

#[derive(Debug, Clone, Copy, PartialEq)]
struct ViewerMetrics {
    default_width: f32,
    default_height: f32,
    transport_button_size: f32,
    transport_button_gap: f32,
    dropdown_row_height: f32,
    dropdown_padding_x: f32,
    dropdown_padding_y: f32,
}

impl ViewerMetrics {
    fn from_theme(theme: &Theme) -> Self {
        let spacing = &theme.spacing;
        Self {
            default_width: spacing.viewer_default_width,
            default_height: spacing.viewer_default_height,
            transport_button_size: spacing.viewer_transport_button_size,
            transport_button_gap: spacing.viewer_transport_button_gap,
            dropdown_row_height: spacing.viewer_dropdown_row_height,
            dropdown_padding_x: spacing.viewer_dropdown_padding_x,
            dropdown_padding_y: spacing.viewer_dropdown_padding_y,
        }
    }

    fn current() -> Self {
        let theme = current_theme();
        Self::from_theme(&theme)
    }
}

/// RGBA preview image presented by [`ViewerSurface`].
pub type ViewerFrameImage = RasterImage;

/// Presentation-only background shown through transparent Viewer pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerCanvasBackground {
    /// Show alpha with a checkerboard pattern.
    #[default]
    Checkerboard,
    /// Show alpha over opaque display black.
    Black,
}

impl ViewerCanvasBackground {
    /// Checker size in logical canvas points, shared with ICC presentation.
    pub const CHECKER_TILE_SIZE: f32 = 16.0;

    /// sRGB canvas, dark overlay, and light overlay in their paint order.
    /// The renderer consumes these same UI facts before device calibration.
    pub fn paint_colors(self, theme: &Theme) -> [Color; 3] {
        match self {
            Self::Black => [Color::BLACK, Color::TRANSPARENT, Color::TRANSPARENT],
            Self::Checkerboard => {
                let mut dark = theme.colors.checkerboard_dark;
                let mut light = theme.colors.checkerboard_light;
                dark.a *= 0.28;
                light.a *= 0.28;
                [theme.colors.viewer_content, dark, light]
            }
        }
    }
}

/// Renderer-registered GPU preview texture presented by [`ViewerSurface`].
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerExternalTextureFrame {
    /// Stable key registered with the active UI renderer.
    pub key: String,
    /// Source frame width in pixels.
    pub width: u32,
    /// Source frame height in pixels.
    pub height: u32,
    /// Exact spatial presentation contract, when the texture was prefiltered
    /// for the current visible Viewer region.
    pub presentation: Option<ViewerExternalTexturePresentation>,
}

impl ViewerExternalTextureFrame {
    /// Create an external GPU texture frame reference.
    ///
    /// Empty keys or invalid dimensions are rejected so missing producer state
    /// becomes a renderer diagnostic instead of a malformed widget command.
    pub fn new(key: impl Into<String>, width: u32, height: u32) -> Option<Self> {
        let key = key.into();
        (!key.is_empty() && width > 0 && height > 0).then_some(Self {
            key,
            width,
            height,
            presentation: None,
        })
    }

    /// Create a prefiltered external texture for an exact Viewer presentation.
    /// Source dimensions describe the Preview raster before Viewer cropping or
    /// spatial filtering; the presentation separately owns the texture extent.
    pub fn new_spatial(
        key: impl Into<String>,
        source_width: u32,
        source_height: u32,
        presentation: ViewerExternalTexturePresentation,
    ) -> Option<Self> {
        let mut frame = Self::new(key, source_width, source_height)?;
        frame.presentation = Some(presentation);
        Some(frame)
    }
}

const VIEWER_SOURCE_COORDINATE_SCALE: u32 = 1_000_000_000;

/// Stable spatial identity shared by Viewer layout and the GPU producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewerExternalTexturePresentation {
    /// Visible output width in physical pixels.
    pub output_width: u32,
    /// Visible output height in physical pixels.
    pub output_height: u32,
    source_rect: [u32; 4],
}

impl ViewerExternalTexturePresentation {
    /// Create a full-frame spatial presentation at an explicit output extent.
    pub fn full_frame(output_width: u32, output_height: u32) -> Option<Self> {
        Self::new(output_width, output_height, Rect::new(0.0, 0.0, 1.0, 1.0))
    }

    fn new(output_width: u32, output_height: u32, source_rect: Rect) -> Option<Self> {
        if output_width == 0
            || output_height == 0
            || source_rect.width <= 0.0
            || source_rect.height <= 0.0
        {
            return None;
        }
        let quantize = |value: f32| {
            (value.clamp(0.0, 1.0) * VIEWER_SOURCE_COORDINATE_SCALE as f32)
                .round()
                .clamp(0.0, VIEWER_SOURCE_COORDINATE_SCALE as f32) as u32
        };
        let left = quantize(source_rect.x);
        let top = quantize(source_rect.y);
        let right = quantize(source_rect.x + source_rect.width);
        let bottom = quantize(source_rect.y + source_rect.height);
        let source_rect = [
            left,
            top,
            right.saturating_sub(left),
            bottom.saturating_sub(top),
        ];
        (source_rect[2] > 0
            && source_rect[3] > 0
            && source_rect[0].saturating_add(source_rect[2]) <= VIEWER_SOURCE_COORDINATE_SCALE
            && source_rect[1].saturating_add(source_rect[3]) <= VIEWER_SOURCE_COORDINATE_SCALE)
            .then_some(Self { output_width, output_height, source_rect })
    }

    /// Return the normalized source region represented by this texture.
    pub fn normalized_source_rect(self) -> Rect {
        let scale = VIEWER_SOURCE_COORDINATE_SCALE as f32;
        Rect::new(
            self.source_rect[0] as f32 / scale,
            self.source_rect[1] as f32 / scale,
            self.source_rect[2] as f32 / scale,
            self.source_rect[3] as f32 / scale,
        )
    }

    /// Stable suffix for external texture/cache identities.
    pub fn key_suffix(self) -> String {
        format!(
            "{}x{}-{:08x}{:08x}{:08x}{:08x}",
            self.output_width,
            self.output_height,
            self.source_rect[0],
            self.source_rect[1],
            self.source_rect[2],
            self.source_rect[3]
        )
    }
}

/// An application-owned drawing for the currently displayed live picture.
pub trait ViewerCanvasOverlay {
    fn paint(
        &self,
        ctx: &mut PaintContext<'_>,
        texture_key: &str,
        geometry: ViewerPresentationGeometry,
    );
}

/// Current pixel-aligned Viewer presentation geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerPresentationGeometry {
    /// Complete sequence canvas rectangle in layout points.
    pub canvas_rect: Rect,
    /// Visible canvas intersection in layout points receiving the prefiltered texture.
    pub visible_rect: Rect,
    /// Stable producer/consumer spatial identity.
    pub presentation: ViewerExternalTexturePresentation,
}

/// Preview frame content presented by [`ViewerSurface`].
#[derive(Debug, Clone)]
pub enum ViewerFrameContent {
    /// CPU RGBA frame uploaded through the renderer-owned raster atlas.
    Raster(ViewerFrameImage),
    /// GPU frame already registered with the renderer texture registry.
    ExternalTexture(ViewerExternalTextureFrame),
}

/// Domain-light Viewer split/wipe layout for one frozen reference image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewerComparisonLayout {
    WipeVertical { position: f32 },
    WipeHorizontal { position: f32 },
    SplitVertical,
    SplitHorizontal,
}

/// Frozen raster and layout painted over the current Viewer frame.
#[derive(Debug, Clone)]
pub struct ViewerComparisonReference {
    pub frame: ViewerFrameImage,
    pub layout: ViewerComparisonLayout,
}

impl ViewerFrameContent {
    /// Source frame dimensions.
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Raster(frame) => (frame.width, frame.height),
            Self::ExternalTexture(frame) => (frame.width, frame.height),
        }
    }
}

/// Semantic tone for the viewer transport status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerStatusTone {
    /// Neutral idle/ready state.
    Neutral,
    /// Active playback or focused preview state.
    Accent,
    /// In-flight work reported with a progress label.
    Progress,
    /// Successful/healthy state.
    Success,
    /// Attention-needed preview state.
    Warning,
    /// Error/unavailable preview state.
    Error,
}

/// Transport or mark control rendered by [`ViewerSurface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerControl {
    /// Mark an in point at the current playhead.
    MarkIn,
    /// Mark an out point at the current playhead.
    MarkOut,
    /// Jump to the first frame of the active sequence.
    JumpStart,
    /// Step one frame backward.
    StepBack,
    /// Toggle preview playback.
    PlayPause,
    /// Step one frame forward.
    StepForward,
    /// Jump to the last content frame of the active sequence.
    JumpEnd,
}

/// Maps a viewer chrome control to an editor action.
pub type ViewerControlAction = dyn Fn(ViewerControl) -> Action;

/// Maps a viewer preview-quality chip activation to an editor action.
pub type ViewerPreviewQualityAction = dyn Fn(f32) -> Action;

/// Maps a viewer zoom chip activation to an editor action.
pub type ViewerZoomAction = dyn Fn(Option<f32>) -> Action;

/// Maps one completed Viewer Power Window gesture to an authoring action.
pub type ViewerPowerWindowAction = dyn Fn(ViewerPowerWindowShape) -> Action;

/// Endpoints on the source grid. The widget never reads display pixels.
pub type ViewerSampleAction = dyn Fn([f32; 2], [f32; 2], Modifiers) -> Action;

pub struct ViewerSamplePicker {
    pub sequence_from_source: [f32; 6],
    pub allow_segment: bool,
    pub action: Box<ViewerSampleAction>,
}

struct SampleDrag {
    canvas: Rect,
    start: Point,
    current: Point,
    local: [f32; 2],
    modifiers: Modifiers,
}

/// Maps one completed Clip transform gesture to an App authoring action.
pub type ViewerClipTransformAction = dyn Fn(ViewerClipTransformEdit) -> Action;
pub type ViewerPaintStrokeAction = dyn Fn(Vec<[f32; 2]>) -> Action;

/// One selectable viewer zoom mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerZoomOption {
    /// User-facing label.
    pub label: &'static str,
    /// Fixed canvas scale. `None` means fit to available viewer space.
    pub scale: Option<f32>,
}

/// One selectable preview resolution mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerPreviewQualityOption {
    /// User-facing label.
    pub label: &'static str,
    /// Preview render resolution scale.
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerDropdown {
    Zoom,
    PreviewQuality,
}

struct PreviewQualityReduction {
    requested: String,
    selected_row: String,
}

/// Preview viewer surface.
pub struct ViewerSurface {
    id: WidgetId,
    bounds: Rect,
    title: String,
    status: String,
    status_tone: ViewerStatusTone,
    status_detail: Option<String>,
    status_detail_open: bool,
    status_detail_scroll: f32,
    resolution_label: String,
    position_label: String,
    duration_label: String,
    zoom_label: String,
    fit_label: String,
    zoom_scale: Option<f32>,
    preview_quality_label: String,
    preview_reduction: Option<PreviewQualityReduction>,
    source_width: u32,
    source_height: u32,
    sample_aspect_ratio: f32,
    playing: bool,
    enabled: bool,
    playback_available: bool,
    frame_content: Option<ViewerFrameContent>,
    comparison_reference: Option<ViewerComparisonReference>,
    canvas_overlay: Option<Box<dyn ViewerCanvasOverlay>>,
    canvas_background: ViewerCanvasBackground,
    empty_message: Option<String>,
    hovered_control: Option<ViewerControl>,
    pressed_control: Option<ViewerControl>,
    hovered_zoom: bool,
    pressed_zoom: bool,
    hovered_preview_quality: bool,
    pressed_preview_quality: bool,
    open_dropdown: Option<ViewerDropdown>,
    hovered_dropdown_index: Option<usize>,
    pressed_dropdown_index: Option<usize>,
    focused: bool,
    focus_visible: bool,
    on_control: Option<Box<ViewerControlAction>>,
    on_zoom: Option<Box<ViewerZoomAction>>,
    on_preview_quality: Option<Box<ViewerPreviewQualityAction>>,
    power_window_editor: Option<PowerWindowEditor>,
    correspondence_editor: Option<correspondence::Editor>,
    on_power_window_edit: Option<Box<ViewerPowerWindowAction>>,
    release_replaced_capture: bool,
    clip_transform_editor: Option<ClipTransformEditor>,
    on_clip_transform_edit: Option<Box<ViewerClipTransformAction>>,
    brush_input: Option<BrushInput>,
    on_paint_stroke: Option<Box<ViewerPaintStrokeAction>>,
    on_pick_brush_source: Option<Box<ViewerPaintStrokeAction>>,
    sample_picker: Option<ViewerSamplePicker>,
    sample_drag: Option<SampleDrag>,
    overlay_viewport: Cell<Option<Rect>>,
    control_icons: Vec<(ViewerControl, VectorIcon)>,
    play_pause_icon: Option<VectorIcon>,
    playing_pause_icon: Option<VectorIcon>,
}

impl ViewerSurface {
    /// Replace the external paint layer for this live canvas.
    pub fn set_canvas_overlay(&mut self, overlay: Option<Box<dyn ViewerCanvasOverlay>>) {
        self.canvas_overlay = overlay;
    }

    /// Create a viewer surface with a title and source dimensions.
    pub fn new(title: impl Into<String>, source_width: u32, source_height: u32) -> Self {
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            title: title.into(),
            status: "无信号".into(),
            status_tone: ViewerStatusTone::Neutral,
            status_detail: None,
            status_detail_open: false,
            status_detail_scroll: 0.0,
            resolution_label: String::new(),
            position_label: "00:00:00:00".into(),
            duration_label: String::new(),
            zoom_label: "适合".into(),
            fit_label: "适合".into(),
            zoom_scale: None,
            preview_quality_label: "1/1".into(),
            preview_reduction: None,
            source_width: source_width.max(1),
            source_height: source_height.max(1),
            sample_aspect_ratio: 1.0,
            playing: false,
            enabled: true,
            playback_available: true,
            frame_content: None,
            comparison_reference: None,
            canvas_overlay: None,
            canvas_background: ViewerCanvasBackground::default(),
            empty_message: None,
            hovered_control: None,
            pressed_control: None,
            hovered_zoom: false,
            pressed_zoom: false,
            hovered_preview_quality: false,
            pressed_preview_quality: false,
            open_dropdown: None,
            hovered_dropdown_index: None,
            pressed_dropdown_index: None,
            focused: false,
            focus_visible: false,
            on_control: None,
            on_zoom: None,
            on_preview_quality: None,
            power_window_editor: None,
            correspondence_editor: None,
            on_power_window_edit: None,
            release_replaced_capture: false,
            clip_transform_editor: None,
            on_clip_transform_edit: None,
            brush_input: None,
            on_paint_stroke: None,
            on_pick_brush_source: None,
            sample_picker: None,
            sample_drag: None,
            overlay_viewport: Cell::new(None),
            control_icons: Vec::new(),
            play_pause_icon: None,
            playing_pause_icon: None,
        }
    }

    /// Set the viewer status label.
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = status.into();
        self
    }

    /// Set the semantic tone used for the viewer transport status.
    pub fn with_status_tone(mut self, tone: ViewerStatusTone) -> Self {
        self.status_tone = tone;
        self
    }

    /// Set the formatted source resolution label.
    pub fn with_resolution_label(mut self, label: impl Into<String>) -> Self {
        self.resolution_label = label.into();
        self
    }

    /// Set the current position label resolved by the Sequence display contract.
    pub fn with_position_label(mut self, label: impl Into<String>) -> Self {
        self.position_label = label.into();
        self
    }

    /// Set the formatted duration label.
    pub fn with_duration_label(mut self, label: impl Into<String>) -> Self {
        self.duration_label = label.into();
        self
    }

    /// Set the displayed canvas zoom mode label.
    pub fn with_zoom_label(mut self, label: impl Into<String>) -> Self {
        self.zoom_label = label.into();
        self
    }

    /// Set the localized label for the fit-to-view zoom option.
    pub fn with_fit_label(mut self, label: impl Into<String>) -> Self {
        self.fit_label = label.into();
        self
    }

    /// Set a fixed canvas zoom scale, or `None` to fit the source in view.
    pub fn with_zoom_scale(mut self, scale: Option<f32>) -> Self {
        self.zoom_scale = scale
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .map(|scale| scale.clamp(0.01, 32.0));
        self
    }

    /// Set the exact Sequence sample aspect ratio used for canvas presentation.
    pub fn with_sample_aspect_ratio(mut self, ratio: SampleAspectRatio) -> Self {
        self.sample_aspect_ratio = ratio.to_f64() as f32;
        self
    }

    /// Set the displayed preview quality / resolution mode label.
    pub fn with_preview_quality_label(self, label: impl Into<String>) -> Self {
        self.with_preview_quality(label, None)
    }

    /// Show the effective playback quality while keeping the user's selection checked.
    pub fn with_preview_quality(
        mut self,
        requested: impl Into<String>,
        reduced: Option<&str>,
    ) -> Self {
        let requested = requested.into();
        if let Some(effective) = reduced.filter(|value| *value != requested) {
            self.preview_quality_label = format!("↓{effective}");
            self.preview_reduction = Some(PreviewQualityReduction {
                selected_row: format!("{requested} → {effective}"),
                requested,
            });
        } else {
            self.preview_quality_label = requested;
            self.preview_reduction = None;
        }
        self
    }

    /// Set whether playback is active.
    pub fn playing(mut self, playing: bool) -> Self {
        self.playing = playing;
        if playing && self.status_tone == ViewerStatusTone::Neutral {
            self.status_tone = ViewerStatusTone::Accent;
        }
        self
    }

    /// Set whether the surface represents an available preview target.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        if !enabled {
            self.clear_interaction_state();
        }
        self
    }

    /// Mark the surface as unavailable.
    pub fn disabled(self) -> Self {
        self.enabled(false)
    }

    /// Set the rendered preview image shown inside the fitted canvas.
    pub fn with_frame_image(mut self, frame_image: ViewerFrameImage) -> Self {
        self.frame_content = Some(ViewerFrameContent::Raster(frame_image));
        self
    }

    /// Set the rendered preview content shown inside the fitted canvas.
    pub fn with_frame_content(mut self, frame_content: ViewerFrameContent) -> Self {
        self.frame_content = Some(frame_content);
        self
    }

    /// Paint one frozen reference over the current frame using a wipe/split layout.
    pub fn with_comparison_reference(mut self, reference: ViewerComparisonReference) -> Self {
        self.comparison_reference = Some(reference);
        self
    }

    /// Select the presentation-only background visible through transparent pixels.
    pub fn with_canvas_background(mut self, background: ViewerCanvasBackground) -> Self {
        self.canvas_background = background;
        self
    }

    /// Update the presentation-only transparent-pixel background.
    pub fn set_canvas_background(&mut self, background: ViewerCanvasBackground) {
        self.canvas_background = background;
    }

    /// Update only playback-frame dependent viewer state.
    pub fn set_playback_frame_state(
        &mut self,
        status: impl Into<String>,
        status_tone: ViewerStatusTone,
        position_label: impl Into<String>,
        playing: bool,
        frame_image: Option<ViewerFrameImage>,
        empty_message: Option<String>,
    ) {
        self.set_playback_frame_content_state(
            status,
            status_tone,
            position_label,
            playing,
            frame_image.map(ViewerFrameContent::Raster),
            empty_message,
        );
    }

    /// Update only playback-frame dependent viewer state with generic frame content.
    pub fn set_playback_frame_content_state(
        &mut self,
        status: impl Into<String>,
        status_tone: ViewerStatusTone,
        position_label: impl Into<String>,
        playing: bool,
        frame_content: Option<ViewerFrameContent>,
        empty_message: Option<String>,
    ) {
        self.status = status.into();
        self.status_tone = status_tone;
        if !self.shows_transport_status() {
            self.status_detail_open = false;
            self.status_detail_scroll = 0.0;
        }
        self.position_label = position_label.into();
        self.playing = playing;
        self.frame_content = frame_content;
        self.empty_message = empty_message;
    }

    /// Set a short message painted inside the canvas when no frame is shown.
    pub fn with_empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = Some(message.into());
        self
    }

    /// Set a custom action mapper for viewer controls.
    pub fn on_control(mut self, action: impl Fn(ViewerControl) -> Action + 'static) -> Self {
        self.on_control = Some(Box::new(action));
        self
    }

    /// Set a custom action for selecting a preview-quality option.
    pub fn on_preview_quality(mut self, action: impl Fn(f32) -> Action + 'static) -> Self {
        self.on_preview_quality = Some(Box::new(action));
        self
    }

    /// Set a custom action for selecting a viewer zoom option.
    pub fn on_zoom(mut self, action: impl Fn(Option<f32>) -> Action + 'static) -> Self {
        self.on_zoom = Some(Box::new(action));
        self
    }

    /// Install an Alt-click probe for the selected effect's input.
    pub fn replace_sample_picker(&mut self, picker: Option<ViewerSamplePicker>) {
        self.release_replaced_capture |= self.sample_drag.take().is_some();
        self.sample_picker = picker;
    }

    /// Present one selected Power Window in source coordinates with its sequence projection.
    pub fn with_power_window(mut self, window: ViewerPowerWindow) -> Self {
        self.power_window_editor = Some(PowerWindowEditor::new(window));
        self
    }

    /// Replace the mask projection and commit mapper together. Call when the
    /// selected mask, author time, evaluated shape or editability changes.
    pub fn replace_power_window_projection(
        &mut self,
        window: Option<(ViewerPowerWindow, Box<ViewerPowerWindowAction>)>,
    ) {
        self.release_replaced_capture |=
            self.power_window_editor.as_ref().is_some_and(PowerWindowEditor::is_dragging);
        (self.power_window_editor, self.on_power_window_edit) = window
            .map_or((None, None), |(overlay, action)| {
                (Some(PowerWindowEditor::new(overlay)), Some(action))
            });
    }

    /// Completed anchor selection. Active gestures are deliberately not exported.
    pub fn selected_power_window_anchors(&self) -> Option<&[usize]> {
        self.power_window_editor.as_ref().map(PowerWindowEditor::selected_anchors)
    }

    /// Restore a completed selection after rebuilding an identical mask projection.
    pub fn restore_power_window_anchors(&mut self, selection: Vec<usize>) {
        if let Some(editor) = &mut self.power_window_editor {
            editor.restore_selected_anchors(selection);
        }
    }

    /// Choose the Viewer-only gesture for selecting mask anchors.
    pub fn with_mask_selection_mode(mut self, mode: ViewerMaskSelectionMode) -> Self {
        if let Some(editor) = &mut self.power_window_editor {
            editor.set_selection_mode(mode);
        }
        self
    }

    /// Apply Viewer-only mask controls without changing geometry or selection.
    pub fn set_mask_editor_presentation(
        &mut self,
        mode: ViewerMaskSelectionMode,
        style: ViewerMaskOverlayStyle,
    ) {
        if let Some(editor) = &mut self.power_window_editor {
            editor.set_selection_mode(mode);
            editor.set_style(style);
        }
    }

    /// Set the one-action commit mapper for completed Power Window gestures.
    pub fn on_power_window_edit(
        mut self,
        action: impl Fn(ViewerPowerWindowShape) -> Action + 'static,
    ) -> Self {
        self.on_power_window_edit = Some(Box::new(action));
        self
    }

    /// Present the selected Clip transform in Sequence pixel coordinates.
    pub fn with_clip_transform(mut self, transform: ViewerClipTransform) -> Self {
        self.clip_transform_editor = Some(ClipTransformEditor::new(transform));
        self
    }

    /// Map one completed gesture to a single stable-address authoring action.
    pub fn on_clip_transform_edit(
        mut self,
        action: impl Fn(ViewerClipTransformEdit) -> Action + 'static,
    ) -> Self {
        self.on_clip_transform_edit = Some(Box::new(action));
        self
    }

    /// Replace the selected Paint projection, discarding any gesture for the previous target.
    pub fn replace_paint_projection(
        &mut self,
        projection: Option<(ViewerClipTransform, Box<ViewerPaintStrokeAction>)>,
    ) {
        self.release_replaced_capture |=
            self.brush_input.as_ref().is_some_and(BrushInput::is_drawing);
        self.brush_input = None;
        self.on_paint_stroke = None;
        self.on_pick_brush_source = None;
        if let Some((transform, action)) = projection {
            self.brush_input = Some(BrushInput::new(transform));
            self.on_paint_stroke = Some(action);
        }
    }

    /// Projection-only distortion grid, physical brush outline and optional Alt-click picker.
    pub fn set_distortion_brush(
        &mut self,
        grid: Vec<Vec<[f32; 2]>>,
        ink: Color,
        size: [f32; 2],
        picker: Option<Box<ViewerPaintStrokeAction>>,
    ) {
        if let Some(input) = &mut self.brush_input {
            input.set_mesh(grid, ink, size);
            self.on_pick_brush_source = picker;
        }
    }

    /// Replace repair overlays for the active brush input, if the viewer has one.
    pub fn set_repair_guides(&mut self, guides: ViewerRepairOverlay) {
        if let Some(input) = &mut self.brush_input {
            input.set_guides(guides);
        }
    }

    /// Set a vector icon used to paint one transport control.
    pub fn with_control_icon(mut self, control: ViewerControl, icon: VectorIcon) -> Self {
        if let Some((_, existing)) =
            self.control_icons.iter_mut().find(|(candidate, _)| *candidate == control)
        {
            *existing = icon;
        } else {
            self.control_icons.push((control, icon));
        }
        self
    }

    /// Set the vector icons used by the playback toggle in paused/playing states.
    pub fn with_play_pause_icons(mut self, play: VectorIcon, pause: VectorIcon) -> Self {
        self.play_pause_icon = Some(play);
        self.playing_pause_icon = Some(pause);
        self
    }

    /// Whether the surface represents an available preview target.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn canvas_viewport_rect(&self) -> Rect {
        viewer_model::canvas_viewport_rect(self.bounds)
    }

    fn canvas_rect(&self) -> Rect {
        viewer_model::canvas_rect(
            self.bounds,
            self.source_width,
            self.source_height,
            self.sample_aspect_ratio,
            self.zoom_scale,
        )
    }

    /// Resolve the visible, pixel-aligned spatial contract for GPU presentation.
    pub fn presentation_geometry(
        &self,
        pixels_per_point: f32,
    ) -> Option<ViewerPresentationGeometry> {
        if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
            return None;
        }
        let canvas_rect = self.canvas_rect();
        let visible_rect = canvas_rect.intersection(&self.canvas_viewport_rect());
        if visible_rect.width <= 0.0 || visible_rect.height <= 0.0 {
            return None;
        }
        let source_rect = Rect::new(
            (visible_rect.x - canvas_rect.x) / canvas_rect.width,
            (visible_rect.y - canvas_rect.y) / canvas_rect.height,
            visible_rect.width / canvas_rect.width,
            visible_rect.height / canvas_rect.height,
        );
        let output_width = (visible_rect.width * pixels_per_point).round().max(1.0);
        let output_height = (visible_rect.height * pixels_per_point).round().max(1.0);
        if !output_width.is_finite()
            || !output_height.is_finite()
            || f64::from(output_width) > f64::from(u32::MAX)
            || f64::from(output_height) > f64::from(u32::MAX)
        {
            return None;
        }
        let presentation = ViewerExternalTexturePresentation::new(
            output_width as u32,
            output_height as u32,
            source_rect,
        )?;
        Some(ViewerPresentationGeometry { canvas_rect, visible_rect, presentation })
    }

    fn metadata_text(&self) -> String {
        if let Some((width, height)) =
            self.frame_content.as_ref().map(ViewerFrameContent::dimensions)
            && (width, height) != (self.source_width, self.source_height)
        {
            return format!("{} · {width}×{height}", self.position_label);
        }
        self.position_label.clone()
    }

    fn shows_transport_status(&self) -> bool {
        !self.status.is_empty()
            && matches!(
                self.status_tone,
                ViewerStatusTone::Progress | ViewerStatusTone::Warning | ViewerStatusTone::Error
            )
    }

    fn transport_readout(&self, width: f32, font: f32) -> String {
        if !self.shows_transport_status() {
            return self.metadata_text();
        }
        // Keep the percentage readable even when the processor label doesn't fit.
        if self.status_tone == ViewerStatusTone::Progress
            && measure_single_line(&self.status, font).0 > width
            && let Some((_, percent)) = self.status.rsplit_once(" · ")
            && percent.ends_with('%')
        {
            return percent.to_owned();
        }
        crate::elide_text_to_width(&self.status, font, width)
    }

    /// Replace the optional detail opened from the transport readout.
    pub fn set_status_detail(&mut self, detail: Option<String>) {
        let detail = detail.filter(|text| !text.is_empty());
        if self.status_detail != detail {
            self.status_detail = detail;
            self.status_detail_open &= self.status_detail.is_some();
            self.status_detail_scroll = 0.0;
        }
    }

    fn transport_readout_rect(&self) -> Rect {
        Rect::new(
            self.bounds.x + 14.0,
            self.bounds.y + self.bounds.height - 24.0,
            (self.control_strip_rect().x - self.bounds.x - 22.0).max(1.0),
            24.0,
        )
    }

    fn status_detail_layout(&self, theme: &Theme) -> Option<(Rect, f32)> {
        let detail = self.status_detail.as_ref()?;
        if !self.status_detail_open || !self.shows_transport_status() {
            return None;
        }
        let anchor = self.transport_readout_rect();
        let width = theme.spacing.tooltip_max_width.min(self.bounds.width - 32.0);
        let available_height = anchor.y - self.bounds.y - 20.0;
        if width <= 24.0 || available_height <= 24.0 {
            return None;
        }
        let height =
            measure_text_box(detail, theme.typography.small.font_size, width - 24.0).1 + 24.0;
        let visible_height = height.min(available_height);
        let rect = Rect::new(
            anchor.x,
            anchor.y - visible_height - 4.0,
            width,
            visible_height,
        );
        Some((rect, height - visible_height))
    }

    fn control_strip_rect(&self) -> Rect {
        viewer_model::control_strip_rect(self.bounds)
    }

    fn visible_controls(&self) -> &'static [ViewerControl] {
        viewer_model::visible_controls(self.bounds.width)
    }

    fn control_rect(&self, control: ViewerControl) -> Rect {
        viewer_model::control_rect(self.bounds, control)
    }

    /// Whether this surface offers a running playback transport.
    pub fn playback_available(mut self, available: bool) -> Self {
        self.playback_available = available;
        self
    }

    fn control_available(&self, control: ViewerControl) -> bool {
        self.enabled && (self.playback_available || control != ViewerControl::PlayPause)
    }

    fn control_at(&self, point: Point) -> Option<ViewerControl> {
        viewer_model::control_at(self.bounds, point)
            .filter(|control| self.control_available(*control))
    }

    fn preview_quality_rect(&self) -> Rect {
        viewer_model::preview_quality_rect(self.bounds, &self.preview_quality_label)
    }

    fn zoom_rect(&self) -> Rect {
        viewer_model::zoom_rect(self.bounds, &self.zoom_label, &self.preview_quality_label)
    }

    fn preview_quality_row(&self, option: ViewerPreviewQualityOption) -> (&str, bool) {
        let requested = self
            .preview_reduction
            .as_ref()
            .map_or(self.preview_quality_label.as_str(), |value| {
                value.requested.as_str()
            });
        let selected =
            option.label == requested || preview_quality_label_for_scale(option.scale) == requested;
        if selected && let Some(reduction) = &self.preview_reduction {
            return (&reduction.selected_row, true);
        }
        (option.label, selected)
    }

    fn preview_quality_at(&self, point: Point) -> bool {
        viewer_model::point_in_rect(self.preview_quality_rect(), point)
    }

    fn zoom_at(&self, point: Point) -> bool {
        viewer_model::point_in_rect(self.zoom_rect(), point)
    }

    fn dropdown_options_len(dropdown: ViewerDropdown) -> usize {
        viewer_model::dropdown_options_len(dropdown)
    }

    fn dropdown_rect(&self, dropdown: ViewerDropdown) -> Rect {
        viewer_model::dropdown_rect(
            self.bounds,
            self.overlay_viewport.get(),
            dropdown,
            &self.zoom_label,
            &self.preview_quality_label,
        )
    }

    fn dropdown_row_rect(&self, dropdown: ViewerDropdown, index: usize) -> Rect {
        viewer_model::dropdown_row_rect(
            self.bounds,
            self.overlay_viewport.get(),
            dropdown,
            &self.zoom_label,
            &self.preview_quality_label,
            index,
        )
    }

    fn dropdown_item_at(&self, point: Point) -> Option<(ViewerDropdown, usize)> {
        viewer_model::dropdown_item_at(
            self.bounds,
            self.overlay_viewport.get(),
            self.open_dropdown,
            &self.zoom_label,
            &self.preview_quality_label,
            point,
        )
    }

    fn dispatch_control(&self, control: ViewerControl, ctx: &mut EventContext) {
        if !self.control_available(control) {
            return;
        }
        let action = self
            .on_control
            .as_ref()
            .map(|mapper| mapper(control))
            .unwrap_or_else(|| default_viewer_control_action(control));
        (ctx.dispatch)(action);
    }

    fn dispatch_preview_quality(&self, scale: f32, ctx: &mut EventContext) {
        if let Some(mapper) = &self.on_preview_quality {
            (ctx.dispatch)(mapper(scale));
        }
    }

    fn dispatch_zoom(&self, scale: Option<f32>, ctx: &mut EventContext) {
        if let Some(mapper) = &self.on_zoom {
            (ctx.dispatch)(mapper(scale));
        }
    }

    fn control_icon(&self, control: ViewerControl) -> Option<&VectorIcon> {
        self.control_icons
            .iter()
            .find_map(|(candidate, icon)| (*candidate == control).then_some(icon))
    }

    /// Retain the widget's routing identity when the shell rebuilds the same Viewer panel.
    pub fn restore_keyboard_identity(&mut self, previous: &Self) {
        self.id = previous.id;
        self.focused = previous.focused;
        self.focus_visible = previous.focus_visible;
    }

    fn focus_from_pointer(&mut self, ctx: &mut EventContext) {
        self.focused = true;
        self.focus_visible = false;
        ctx.focus.request_focus(self.id);
    }

    fn keyboard_control(&self, key: KeyCode, modifiers: Modifiers) -> Option<ViewerControl> {
        viewer_model::keyboard_control(key, modifiers)
    }

    fn clear_interaction_state(&mut self) -> bool {
        let changed = self.sample_drag.take().is_some()
            || self.hovered_control.is_some()
            || self.status_detail_open
            || self.pressed_control.is_some()
            || self.hovered_zoom
            || self.pressed_zoom
            || self.hovered_preview_quality
            || self.pressed_preview_quality
            || self.open_dropdown.is_some()
            || self.hovered_dropdown_index.is_some()
            || self.pressed_dropdown_index.is_some()
            || self.focused
            || self.focus_visible;
        // Clear every editor even when another interaction changed.
        let correspondence_changed =
            self.correspondence_editor.as_mut().is_some_and(correspondence::Editor::cancel);
        let power_window_changed =
            self.power_window_editor.as_mut().is_some_and(PowerWindowEditor::cancel);
        let transform_changed =
            self.clip_transform_editor.as_mut().is_some_and(ClipTransformEditor::cancel);
        let paint_changed = self.brush_input.as_mut().is_some_and(BrushInput::cancel);
        self.hovered_control = None;
        self.pressed_control = None;
        self.hovered_zoom = false;
        self.pressed_zoom = false;
        self.hovered_preview_quality = false;
        self.pressed_preview_quality = false;
        self.open_dropdown = None;
        self.status_detail_open = false;
        self.hovered_dropdown_index = None;
        self.pressed_dropdown_index = None;
        self.focused = false;
        self.focus_visible = false;
        changed
            || power_window_changed
            || transform_changed
            || paint_changed
            || correspondence_changed
    }

    fn cancel_pointer_interaction(&mut self, ctx: &mut EventContext) {
        if self.sample_drag.is_some()
            || self.power_window_editor.as_ref().is_some_and(PowerWindowEditor::is_dragging)
            || self
                .correspondence_editor
                .as_ref()
                .is_some_and(correspondence::Editor::dragging)
            || self.brush_input.as_ref().is_some_and(BrushInput::is_drawing)
            || self
                .clip_transform_editor
                .as_ref()
                .is_some_and(ClipTransformEditor::is_dragging)
        {
            ctx.release_pointer_capture(self.id);
        }
        if self.clear_interaction_state() {
            ctx.request_repaint();
        }
    }

    /// Replace a Clip's correspondence overlay when its author projection changes.
    pub fn replace_correspondence_projection(
        &mut self,
        model: Option<(
            correspondence::ViewerCorrespondence,
            Box<correspondence::CorrespondenceAction>,
        )>,
    ) {
        self.release_replaced_capture |= self
            .correspondence_editor
            .as_ref()
            .is_some_and(correspondence::Editor::dragging);
        self.correspondence_editor =
            model.and_then(|(model, edit)| correspondence::Editor::new(model, edit));
    }
}

impl Widget for ViewerSurface {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let metrics = ViewerMetrics::current();
        constraint.constrain(Size::new(metrics.default_width, metrics.default_height))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if std::mem::take(&mut self.release_replaced_capture) {
            ctx.release_pointer_capture(self.id);
        }
        if !self.enabled {
            self.cancel_pointer_interaction(ctx);
            return EventResult::Ignored;
        }

        if self.open_dropdown.is_some() {
            match event {
                UiEvent::MouseDown { button: MouseButton::Left, position, .. }
                    if self.dropdown_item_at(*position).is_some()
                        || self.zoom_at(*position)
                        || self.preview_quality_at(*position) => {}
                UiEvent::MouseDown { button: MouseButton::Left, .. }
                | UiEvent::KeyDown { key: KeyCode::Escape, .. } => {
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    self.pressed_dropdown_index = None;
                    ctx.release_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                UiEvent::MouseUp { button: MouseButton::Left, .. } => {}
                UiEvent::MouseDown { .. }
                | UiEvent::MouseUp { .. }
                | UiEvent::MouseWheel { .. } => return EventResult::Handled,
                _ => {}
            }
        }

        match event {
            UiEvent::MouseWheel { position, delta, modifiers }
                if self.enabled
                    && self.on_zoom.is_some()
                    && self.canvas_viewport_rect().contains(*position)
                    && (modifiers.ctrl ^ modifiers.meta)
                    && !modifiers.alt
                    && delta.is_finite() =>
            {
                if !self.has_active_pointer_interaction() && *delta != 0.0 {
                    let fit = self.canvas_rect().height / (self.source_height.max(1) as f32);
                    let scale = self.zoom_scale.unwrap_or(fit);
                    let next = (scale * (-*delta / 100.0).clamp(-1.0, 1.0).exp()).clamp(0.1, 4.0);
                    if (scale - next).abs() > f32::EPSILON {
                        self.dispatch_zoom(Some(next), ctx);
                        ctx.request_repaint();
                    }
                }
                EventResult::Handled
            }
            UiEvent::MouseMove { position, .. } => {
                let canvas = self.canvas_rect();
                if let Some(drag) = &mut self.sample_drag {
                    drag.current = *position;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(editor) = self.correspondence_editor.as_mut().filter(|e| e.dragging()) {
                    editor.update(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    );
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(brush) = self.brush_input.as_mut()
                    && brush.hover(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    )
                {
                    ctx.request_repaint();
                }
                if let Some(paint) = self.brush_input.as_mut().filter(|paint| paint.is_drawing()) {
                    if paint.extend(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    ) {
                        ctx.request_repaint();
                    }
                    return EventResult::Handled;
                }
                if let Some(editor) = self.power_window_editor.as_mut()
                    && (editor.is_dragging() || canvas.contains(*position))
                    && editor.pointer_move(canvas, *position)
                {
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(editor) = self.clip_transform_editor.as_mut()
                    && self.correspondence_editor.is_none()
                    && (editor.is_dragging() || canvas.contains(*position))
                    && editor.pointer_move(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    )
                {
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                let hovered = self.control_at(*position);
                let hovered_zoom = self.zoom_at(*position);
                let hovered_preview_quality = self.preview_quality_at(*position);
                let hovered_dropdown_index =
                    self.dropdown_item_at(*position).map(|(_, index)| index);
                if hovered != self.hovered_control
                    || hovered_zoom != self.hovered_zoom
                    || hovered_preview_quality != self.hovered_preview_quality
                    || hovered_dropdown_index != self.hovered_dropdown_index
                {
                    self.hovered_control = hovered;
                    self.hovered_zoom = hovered_zoom;
                    self.hovered_preview_quality = hovered_preview_quality;
                    self.hovered_dropdown_index = hovered_dropdown_index;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if hovered.is_some()
                    || hovered_zoom
                    || hovered_preview_quality
                    || hovered_dropdown_index.is_some()
                {
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            UiEvent::MouseDown { position, button: MouseButton::Left, modifiers } => {
                if self.status_detail.is_some()
                    && self.shows_transport_status()
                    && self.transport_readout_rect().contains(*position)
                {
                    self.focus_from_pointer(ctx);
                    self.open_dropdown = None;
                    self.status_detail_open = !self.status_detail_open;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self
                    .status_detail_layout(&current_theme())
                    .is_some_and(|(rect, _)| rect.contains(*position))
                {
                    return EventResult::Handled;
                }
                if std::mem::take(&mut self.status_detail_open) {
                    ctx.request_repaint();
                }
                if let Some((dropdown, index)) = self.dropdown_item_at(*position) {
                    self.open_dropdown = Some(dropdown);
                    self.hovered_dropdown_index = Some(index);
                    self.pressed_dropdown_index = Some(index);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if !self.bounds.contains(*position) {
                    if self.open_dropdown.is_some() {
                        self.open_dropdown = None;
                        self.hovered_dropdown_index = None;
                        self.pressed_dropdown_index = None;
                        ctx.request_repaint();
                    }
                    return EventResult::Ignored;
                }
                self.focus_from_pointer(ctx);
                let canvas = self.canvas_rect();
                if modifiers.alt
                    && canvas.contains(*position)
                    && let Some(picker) = &self.sample_picker
                {
                    if let Some(local) =
                        power_window::CanvasProjection::new(canvas, picker.sequence_from_source)
                            .and_then(|projection| projection.source(*position))
                            .filter(|p| p.iter().all(|v| (0.0..1.0).contains(v)))
                    {
                        if picker.allow_segment {
                            self.sample_drag = Some(SampleDrag {
                                canvas,
                                start: *position,
                                current: *position,
                                local,
                                modifiers: *modifiers,
                            });
                            ctx.request_pointer_capture(self.id);
                            ctx.request_repaint();
                        } else {
                            (ctx.dispatch)((picker.action)(local, local, *modifiers));
                        }
                    }
                    return EventResult::Handled;
                }
                if let Some(editor) = self.correspondence_editor.as_mut()
                    && editor.begin(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                        modifiers.shift,
                    )
                {
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(paint) = self.brush_input.as_mut()
                    && paint.begin(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    )
                {
                    if modifiers.alt
                        && let Some(pick) = self.on_pick_brush_source.as_ref()
                    {
                        if let Some(path) = paint.finish(
                            canvas,
                            [self.source_width as f32, self.source_height as f32],
                            *position,
                        ) {
                            (ctx.dispatch)(pick(path));
                        }
                        ctx.request_repaint();
                        return EventResult::Handled;
                    }
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if modifiers.alt
                    && self.on_power_window_edit.is_some()
                    && let Some(shape) = self
                        .power_window_editor
                        .as_mut()
                        .and_then(|editor| editor.insert_bezier_point(canvas, *position))
                {
                    if let Some(mapper) = self.on_power_window_edit.as_ref() {
                        (ctx.dispatch)(mapper(shape));
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if *modifiers == (Modifiers { shift: true, ..Modifiers::default() })
                    && canvas.contains(*position)
                    && self.canvas_viewport_rect().contains(*position)
                    && let Some(editor) = self.power_window_editor.as_mut()
                {
                    if editor.start_anchor_selection(canvas, *position) {
                        ctx.request_pointer_capture(self.id);
                        ctx.request_repaint();
                    }
                    return EventResult::Handled;
                }
                if let Some(editor) = self.power_window_editor.as_mut()
                    && editor.pointer_down(canvas, *position)
                {
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(editor) = self.clip_transform_editor.as_mut()
                    && self.correspondence_editor.is_none()
                    && editor.pointer_down(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    )
                {
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(control) = self.control_at(*position) {
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    self.pressed_dropdown_index = None;
                    self.pressed_control = Some(control);
                    self.hovered_control = Some(control);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self.zoom_at(*position) {
                    self.pressed_zoom = true;
                    self.hovered_zoom = true;
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    self.pressed_dropdown_index = None;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self.preview_quality_at(*position) {
                    self.pressed_preview_quality = true;
                    self.hovered_preview_quality = true;
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    self.pressed_dropdown_index = None;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self.open_dropdown.is_some() {
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    self.pressed_dropdown_index = None;
                    ctx.request_repaint();
                }
                EventResult::Handled
            }
            UiEvent::FocusGained { source } => {
                self.focused = true;
                self.focus_visible = source.is_focus_visible();
                EventResult::Handled
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. } => {
                let canvas = self.canvas_rect();
                if let Some(drag) = self.sample_drag.take() {
                    ctx.release_pointer_capture(self.id);
                    ctx.request_repaint();
                    if let Some(picker) = &self.sample_picker
                        && drag.canvas == canvas
                        && canvas.contains(*position)
                        && let Some(end) =
                            power_window::CanvasProjection::new(canvas, picker.sequence_from_source)
                                .and_then(|p| p.source(*position))
                                .filter(|p| p.iter().all(|v| (0.0..1.0).contains(v)))
                    {
                        (ctx.dispatch)((picker.action)(drag.local, end, drag.modifiers));
                    }
                    return EventResult::Handled;
                }
                if let Some(editor) = self.correspondence_editor.as_mut().filter(|e| e.dragging()) {
                    let action = editor.finish(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    );
                    ctx.release_pointer_capture(self.id);
                    if let Some(action) = action {
                        (ctx.dispatch)(action);
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(paint) = self.brush_input.as_mut().filter(|paint| paint.is_drawing()) {
                    let path = paint.finish(
                        canvas,
                        [self.source_width as f32, self.source_height as f32],
                        *position,
                    );
                    ctx.release_pointer_capture(self.id);
                    if let (Some(path), Some(action)) = (path, self.on_paint_stroke.as_ref()) {
                        (ctx.dispatch)(action(path));
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self.power_window_editor.as_ref().is_some_and(PowerWindowEditor::is_dragging) {
                    let committed = self
                        .power_window_editor
                        .as_mut()
                        .and_then(|editor| editor.pointer_up(canvas, *position));
                    ctx.release_pointer_capture(self.id);
                    if let (Some(shape), Some(mapper)) =
                        (committed, self.on_power_window_edit.as_ref())
                    {
                        (ctx.dispatch)(mapper(shape));
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if self
                    .clip_transform_editor
                    .as_ref()
                    .is_some_and(ClipTransformEditor::is_dragging)
                {
                    let committed = self.clip_transform_editor.as_mut().and_then(|editor| {
                        editor.pointer_up(
                            canvas,
                            [self.source_width as f32, self.source_height as f32],
                            *position,
                        )
                    });
                    ctx.release_pointer_capture(self.id);
                    if let (Some(edit), Some(mapper)) =
                        (committed, self.on_clip_transform_edit.as_ref())
                    {
                        (ctx.dispatch)(mapper(edit));
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                let pressed_dropdown_index = self.pressed_dropdown_index.take();
                if let Some((dropdown, hovered_index)) = self.dropdown_item_at(*position)
                    && pressed_dropdown_index == Some(hovered_index)
                    && self.open_dropdown == Some(dropdown)
                {
                    match dropdown {
                        ViewerDropdown::Zoom => {
                            let option = VIEWER_ZOOM_OPTIONS[hovered_index];
                            self.dispatch_zoom(option.scale, ctx);
                        }
                        ViewerDropdown::PreviewQuality => {
                            let option = VIEWER_PREVIEW_QUALITY_OPTIONS[hovered_index];
                            self.dispatch_preview_quality(option.scale, ctx);
                        }
                    }
                    self.open_dropdown = None;
                    self.hovered_dropdown_index = None;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                let pressed = self.pressed_control.take();
                let hovered = self.control_at(*position);
                self.hovered_control = hovered;
                if let Some(control) = pressed {
                    if hovered == Some(control) {
                        self.dispatch_control(control, ctx);
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                let pressed_zoom = self.pressed_zoom;
                self.pressed_zoom = false;
                self.hovered_zoom = self.zoom_at(*position);
                if pressed_zoom {
                    if self.hovered_zoom {
                        self.open_dropdown = Some(ViewerDropdown::Zoom);
                        self.hovered_dropdown_index = None;
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                let pressed_preview_quality = self.pressed_preview_quality;
                self.pressed_preview_quality = false;
                self.hovered_preview_quality = self.preview_quality_at(*position);
                if pressed_preview_quality {
                    if self.hovered_preview_quality {
                        self.open_dropdown = Some(ViewerDropdown::PreviewQuality);
                        self.hovered_dropdown_index = None;
                    }
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            UiEvent::FocusLost => {
                self.cancel_pointer_interaction(ctx);
                EventResult::Handled
            }
            UiEvent::MouseWheel { delta, position, .. }
                if let Some((rect, maximum)) = self.status_detail_layout(&current_theme())
                    && rect.contains(*position) =>
            {
                self.status_detail_scroll =
                    (self.status_detail_scroll - *delta * 24.0).clamp(0.0, maximum);
                ctx.request_repaint();
                EventResult::Handled
            }
            UiEvent::KeyDown { key, modifiers } if self.focused => {
                if *key == KeyCode::Escape && std::mem::take(&mut self.status_detail_open) {
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if *key == KeyCode::Escape
                    && (self.sample_drag.take().is_some()
                        || self.power_window_editor.as_mut().is_some_and(PowerWindowEditor::cancel)
                        || self
                            .correspondence_editor
                            .as_mut()
                            .is_some_and(correspondence::Editor::cancel)
                        || self
                            .clip_transform_editor
                            .as_mut()
                            .is_some_and(ClipTransformEditor::cancel))
                {
                    ctx.release_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                if let Some(control) = self.keyboard_control(*key, *modifiers) {
                    self.dispatch_control(control, ctx);
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            _ => EventResult::Ignored,
        }
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let colors = &ctx.theme.colors;
        let spacing = &ctx.theme.spacing;
        let typography = &ctx.theme.typography;
        let viewport = self.canvas_viewport_rect();
        let canvas = self.canvas_rect();

        ctx.encoder.draw_rect(self.bounds, colors.viewer_panel, 0.0);
        if self.focus_visible {
            paint_focus_ring(ctx, self.bounds.inset(2.0, 2.0), spacing.radius_lg);
        }
        ctx.push_clip(viewport);
        ctx.encoder.draw_rect(viewport, colors.viewer_stage, 0.0);
        ctx.push_clip(canvas);
        ctx.encoder.draw_rect(canvas, colors.viewer_content, 0.0);
        if self.enabled {
            match self.canvas_background {
                ViewerCanvasBackground::Checkerboard => paint::paint_checkerboard(ctx, canvas),
                ViewerCanvasBackground::Black => ctx.encoder.draw_rect(canvas, Color::BLACK, 0.0),
            }
            if let Some(frame) = &self.frame_content {
                let overlay =
                    self.canvas_overlay.as_ref().filter(|_| self.comparison_reference.is_none());
                match frame {
                    ViewerFrameContent::Raster(frame) => {
                        ctx.encoder.draw_raster_image(
                            &frame.key,
                            canvas,
                            frame.width,
                            frame.height,
                            frame.color_space,
                            Arc::clone(&frame.rgba),
                            Color::WHITE,
                        );
                        if let Some(overlay) = overlay
                            && let Some(geometry) = self.presentation_geometry(ctx.pixels_per_point)
                        {
                            overlay.paint(ctx, &frame.key, geometry);
                        }
                    }
                    ViewerFrameContent::ExternalTexture(frame) => match frame.presentation {
                        Some(presentation) => {
                            if let Some(geometry) = self
                                .presentation_geometry(ctx.pixels_per_point)
                                .filter(|geometry| geometry.presentation == presentation)
                            {
                                ctx.encoder.draw_external_texture(
                                    &frame.key,
                                    geometry.visible_rect,
                                    Rect::new(0.0, 0.0, 1.0, 1.0),
                                    Color::WHITE,
                                );
                                if let Some(overlay) = overlay {
                                    overlay.paint(ctx, &frame.key, geometry);
                                }
                            }
                        }
                        None => ctx.encoder.draw_external_texture(
                            &frame.key,
                            canvas,
                            Rect::new(0.0, 0.0, 1.0, 1.0),
                            Color::WHITE,
                        ),
                    },
                }
            }
            if self.frame_content.is_some()
                && let Some(reference) = &self.comparison_reference
            {
                let (position, vertical) = match reference.layout {
                    ViewerComparisonLayout::WipeVertical { position } => {
                        (position.clamp(0.0, 1.0), true)
                    }
                    ViewerComparisonLayout::WipeHorizontal { position } => {
                        (position.clamp(0.0, 1.0), false)
                    }
                    ViewerComparisonLayout::SplitVertical => (0.5, true),
                    ViewerComparisonLayout::SplitHorizontal => (0.5, false),
                };
                let reference_clip = if vertical {
                    Rect::new(canvas.x, canvas.y, canvas.width * position, canvas.height)
                } else {
                    Rect::new(canvas.x, canvas.y, canvas.width, canvas.height * position)
                };
                if reference_clip.width > 0.0 && reference_clip.height > 0.0 {
                    ctx.push_clip(reference_clip);
                    ctx.encoder.draw_raster_image(
                        &reference.frame.key,
                        canvas,
                        reference.frame.width,
                        reference.frame.height,
                        reference.frame.color_space,
                        Arc::clone(&reference.frame.rgba),
                        Color::WHITE,
                    );
                    ctx.pop_clip();
                }
                if position > 0.0 && position < 1.0 {
                    if vertical {
                        let x = canvas.x + canvas.width * position;
                        ctx.encoder.draw_rect(
                            Rect::new(x - 0.5, canvas.y, 1.0, canvas.height),
                            Color::WHITE,
                            0.0,
                        );
                    } else {
                        let y = canvas.y + canvas.height * position;
                        ctx.encoder.draw_rect(
                            Rect::new(canvas.x, y - 0.5, canvas.width, 1.0),
                            Color::WHITE,
                            0.0,
                        );
                    }
                }
            }
        }
        if self.frame_content.is_none()
            && let Some(message) =
                self.empty_message.as_deref().filter(|message| !message.is_empty())
        {
            let message_rect = Rect::new(
                canvas.x + 12.0,
                canvas.y + (canvas.height - 22.0) * 0.5,
                (canvas.width - 24.0).max(1.0),
                22.0,
            );
            ctx.encoder.draw_rect(
                Rect::new(
                    message_rect.x - 8.0,
                    message_rect.y - 8.0,
                    message_rect.width + 16.0,
                    message_rect.height + 16.0,
                ),
                colors.popover,
                4.0,
            );
            ctx.encoder.draw_text_box(
                message,
                typography.body.font_size,
                Point::new(message_rect.x, message_rect.y),
                message_rect.width,
                colors.popover_foreground,
            );
        }
        paint::paint_safe_guides(ctx, canvas, self.enabled);
        if let Some(editor) = &self.power_window_editor {
            editor.paint(ctx, canvas);
        }
        if let Some(editor) = &self.correspondence_editor {
            editor.paint(
                ctx,
                canvas,
                [self.source_width as f32, self.source_height as f32],
            );
        }
        if let Some(editor) = &self.clip_transform_editor
            && self.correspondence_editor.is_none()
            && self.brush_input.is_none()
        {
            editor.paint(
                ctx,
                canvas,
                [self.source_width as f32, self.source_height as f32],
            );
        }
        if let Some(paint) = &self.brush_input {
            paint.paint(
                ctx,
                canvas,
                [self.source_width as f32, self.source_height as f32],
            );
        }
        if let Some(drag) = &self.sample_drag {
            ctx.encoder.draw_line(drag.start, drag.current, 3., colors.viewer_panel);
            ctx.encoder.draw_line(drag.start, drag.current, 1., colors.popover_foreground);
        }
        ctx.pop_clip();
        ctx.pop_clip();

        self.paint_transport_controls(ctx);

        let anchor = self.transport_readout_rect();
        let readout = self.transport_readout(anchor.width, typography.small.font_size);
        let tone = match self.status_tone {
            ViewerStatusTone::Warning => colors.warning,
            ViewerStatusTone::Error => colors.error,
            ViewerStatusTone::Progress => colors.foreground,
            _ => colors.muted_foreground,
        };
        ctx.encoder.draw_text_box(
            &readout,
            typography.small.font_size,
            Point::new(anchor.x, anchor.y),
            anchor.width,
            tone,
        );

        self.paint_chrome_chip(
            ctx,
            self.zoom_rect(),
            &self.zoom_label,
            self.hovered_zoom,
            self.pressed_zoom,
            self.open_dropdown == Some(ViewerDropdown::Zoom),
        );
        self.paint_chrome_chip(
            ctx,
            self.preview_quality_rect(),
            &self.preview_quality_label,
            self.hovered_preview_quality,
            self.pressed_preview_quality,
            self.open_dropdown == Some(ViewerDropdown::PreviewQuality),
        );
    }

    fn paint_overlay(&self, ctx: &mut PaintContext) {
        if let Some((rect, max_scroll)) = self.status_detail_layout(ctx.theme)
            && let Some(detail) = &self.status_detail
        {
            let colors = &ctx.theme.colors;
            let radius = ctx.theme.spacing.radius_md;
            ctx.encoder.draw_rect(rect, colors.border, radius);
            ctx.encoder.draw_rect(rect.inset(1.0, 1.0), colors.popover, radius);
            ctx.push_clip(rect.inset(8.0, 8.0));
            ctx.encoder.draw_text_box(
                detail,
                ctx.theme.typography.small.font_size,
                Point::new(
                    rect.x + 12.0,
                    rect.y + 12.0 - self.status_detail_scroll.min(max_scroll),
                ),
                rect.width - 24.0,
                colors.popover_foreground,
            );
            ctx.pop_clip();
        }
        if self.open_dropdown.is_none() {
            self.overlay_viewport.set(None);
            return;
        }
        self.overlay_viewport.set(Some(ctx.clip_rect));
        self.paint_open_dropdown(ctx);
    }

    fn overlay_hit_test(&self, _point: Point) -> bool {
        self.enabled && self.open_dropdown.is_some()
    }

    fn touch_drag(&self, _position: Point) -> mondrian_ui_core::widget::TouchDrag {
        mondrian_ui_core::widget::TouchDrag::Canvas
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn can_focus(&self) -> bool {
        self.enabled
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(self.id, AccessibilityRole::Canvas)
                .with_name(self.title.clone())
                .with_state(AccessibilityState {
                    focusable: self.enabled,
                    focused: self.focused,
                    disabled: !self.enabled,
                    pressed: Some(
                        self.pressed_control.is_some()
                            || self.pressed_zoom
                            || self.pressed_preview_quality
                            || self.pressed_dropdown_index.is_some(),
                    ),
                    expanded: Some(self.open_dropdown.is_some()),
                    ..AccessibilityState::default()
                })
                .with_value(AccessibilityValue::Viewer {
                    source_width: self.source_width,
                    source_height: self.source_height,
                    frame_size: self.frame_content.as_ref().map(ViewerFrameContent::dimensions),
                    zoom_scale: self.zoom_scale,
                }),
        )
    }

    fn accessibility_bounds(&self) -> Option<Rect> {
        Some(self.bounds)
    }

    fn accessibility_virtual_children(&self) -> Vec<AccessibilityVirtualNode> {
        if let Some(detail) = &self.status_detail
            && self.shows_transport_status()
        {
            return vec![AccessibilityVirtualNode {
                key: 1,
                role: AccessibilityRole::Button,
                name: format!("{}. {}", self.status, detail),
                bounds: self.transport_readout_rect(),
                enabled: self.enabled,
            }];
        }
        Vec::new()
    }
}

impl ViewerSurface {
    fn paint_transport_controls(&self, ctx: &mut PaintContext) {
        for &control in self.visible_controls() {
            self.paint_transport_control(ctx, control);
        }
    }

    fn paint_transport_control(&self, ctx: &mut PaintContext, control: ViewerControl) {
        let colors = &ctx.theme.colors;
        let radius = ctx.theme.spacing.radius_sm;
        let rect = self.control_rect(control);
        let hovered = self.hovered_control == Some(control);
        let active = control == ViewerControl::PlayPause && self.playing;
        let (bg, icon) =
            crate::paint::tool_colors(colors, self.control_available(control), hovered, active);

        ctx.encoder.draw_rect(rect, bg, radius);
        let vector_icon = if control == ViewerControl::PlayPause && self.playing {
            self.playing_pause_icon.as_ref()
        } else if control == ViewerControl::PlayPause {
            self.play_pause_icon.as_ref().or_else(|| self.control_icon(control))
        } else {
            self.control_icon(control)
        };
        if let Some(vector_icon) = vector_icon {
            let icon_size = 14.0_f32.min(rect.width - 6.0).min(rect.height - 6.0).max(1.0);
            let icon_rect = Rect::new(
                rect.x + (rect.width - icon_size) * 0.5,
                rect.y + (rect.height - icon_size) * 0.5,
                icon_size,
                icon_size,
            );
            vector_icon.paint(ctx, icon_rect, icon);
            return;
        }
        match control {
            ViewerControl::MarkIn => {
                paint::paint_mark_in_icon(ctx, rect, icon);
            }
            ViewerControl::MarkOut => {
                paint::paint_mark_out_icon(ctx, rect, icon);
            }
            ViewerControl::JumpStart => {
                ctx.encoder.draw_rect(
                    Rect::new(rect.x + 7.0, rect.y + 7.0, 2.0, 12.0),
                    color_with_alpha(icon, 0.9),
                    1.0,
                );
                paint::paint_left_triangle(ctx, rect, 10.0, icon);
            }
            ViewerControl::StepBack => {
                paint::paint_left_triangle(ctx, rect, 8.0, icon);
            }
            ViewerControl::PlayPause if self.playing => {
                ctx.encoder
                    .draw_rect(Rect::new(rect.x + 8.0, rect.y + 7.0, 3.0, 12.0), icon, 1.0);
                ctx.encoder
                    .draw_rect(Rect::new(rect.x + 15.0, rect.y + 7.0, 3.0, 12.0), icon, 1.0);
            }
            ViewerControl::PlayPause => {
                ctx.encoder.draw_triangles(
                    &[
                        Point::new(rect.x + 10.0, rect.y + 6.0),
                        Point::new(rect.x + 10.0, rect.y + 20.0),
                        Point::new(rect.x + 19.0, rect.y + 13.0),
                    ],
                    icon,
                );
            }
            ViewerControl::StepForward => {
                paint::paint_right_triangle(ctx, rect, 8.0, icon);
            }
            ViewerControl::JumpEnd => {
                paint::paint_right_triangle(ctx, rect, 8.0, icon);
                ctx.encoder.draw_rect(
                    Rect::new(rect.x + 17.0, rect.y + 7.0, 2.0, 12.0),
                    color_with_alpha(icon, 0.9),
                    1.0,
                );
            }
        }
    }

    fn paint_chrome_chip(
        &self,
        ctx: &mut PaintContext,
        rect: Rect,
        label: &str,
        hovered: bool,
        pressed: bool,
        open: bool,
    ) {
        if rect.width <= 0.0 || rect.height <= 0.0 || label.is_empty() {
            return;
        }
        let colors = &ctx.theme.colors;
        let fill = if pressed || open {
            colors.surface_2
        } else if hovered {
            colors.accent
        } else {
            Color::TRANSPARENT
        };
        ctx.encoder.draw_rect(rect, fill, ctx.theme.spacing.radius_sm);
        let style = &ctx.theme.typography.small;
        let label_width = measure_single_line(label, style.font_size).0;
        let caret_width = 6.0;
        let caret_gap = 6.0;
        let content_width =
            (label_width + caret_gap + caret_width).min((rect.width - 12.0).max(1.0));
        let content_x = rect.x + (rect.width - content_width).max(0.0) * 0.5;
        let text_color = if hovered || open {
            colors.foreground
        } else {
            colors.muted_foreground
        };
        ctx.push_clip(rect.inset(6.0, 0.0));
        ctx.encoder.draw_text(
            label,
            style.font_size,
            Point::new(content_x, centered_text_origin_y(rect, style.line_height)),
            text_color,
        );
        let caret_x = content_x + label_width + caret_gap;
        let caret_y = rect.y + rect.height * 0.5 + if open { -1.0 } else { 1.0 };
        let caret = if open {
            [
                Point::new(caret_x, caret_y + 2.0),
                Point::new(caret_x + caret_width, caret_y + 2.0),
                Point::new(caret_x + caret_width * 0.5, caret_y - 2.0),
            ]
        } else {
            [
                Point::new(caret_x, caret_y - 2.0),
                Point::new(caret_x + caret_width, caret_y - 2.0),
                Point::new(caret_x + caret_width * 0.5, caret_y + 2.0),
            ]
        };
        ctx.encoder.draw_triangles(&caret, color_with_alpha(text_color, 0.86));
        ctx.pop_clip();
    }

    fn paint_open_dropdown(&self, ctx: &mut PaintContext) {
        let Some(dropdown) = self.open_dropdown else {
            return;
        };
        let menu = self.dropdown_rect(dropdown);
        if menu.width <= 0.0 || menu.height <= 0.0 {
            return;
        }
        let colors = &ctx.theme.colors;
        let radius = ctx.theme.spacing.radius_md;
        ctx.encoder.draw_rect(menu, soft_border(colors.border), radius);
        ctx.encoder.draw_rect(menu.inset(1.0, 1.0), colors.popover, radius - 1.0);
        for index in 0..Self::dropdown_options_len(dropdown) {
            let row = self.dropdown_row_rect(dropdown, index);
            let hovered = self.hovered_dropdown_index == Some(index);
            if hovered {
                ctx.encoder.draw_rect(row, colors.accent, ctx.theme.spacing.radius_sm);
            }
            let (label, selected) = match dropdown {
                ViewerDropdown::Zoom => {
                    let option = VIEWER_ZOOM_OPTIONS[index];
                    (
                        if index == 0 {
                            self.fit_label.as_str()
                        } else {
                            option.label
                        },
                        viewer_zoom_option_selected(option, self.zoom_scale),
                    )
                }
                ViewerDropdown::PreviewQuality => {
                    self.preview_quality_row(VIEWER_PREVIEW_QUALITY_OPTIONS[index])
                }
            };
            let style = &ctx.theme.typography.small;
            let text_color = if hovered {
                colors.foreground
            } else {
                colors.popover_foreground
            };
            let visual = MenuVisualTokens::from_theme(ctx.theme);
            let check_lane = visual.row_padding_x + visual.row_icon_size + visual.row_icon_gap;
            if selected {
                paint_menu_checkmark(ctx, row, text_color);
            }
            ctx.encoder.draw_text(
                label,
                style.font_size,
                Point::new(
                    row.x + check_lane,
                    centered_text_origin_y(row, style.line_height),
                ),
                text_color,
            );
        }
    }
}

const FULL_VIEWER_CONTROLS: [ViewerControl; 5] = [
    ViewerControl::JumpStart,
    ViewerControl::StepBack,
    ViewerControl::PlayPause,
    ViewerControl::StepForward,
    ViewerControl::JumpEnd,
];

const JUMP_VIEWER_CONTROLS: [ViewerControl; 5] = [
    ViewerControl::JumpStart,
    ViewerControl::StepBack,
    ViewerControl::PlayPause,
    ViewerControl::StepForward,
    ViewerControl::JumpEnd,
];

const BASIC_VIEWER_CONTROLS: [ViewerControl; 3] = [
    ViewerControl::StepBack,
    ViewerControl::PlayPause,
    ViewerControl::StepForward,
];

const MINIMAL_VIEWER_CONTROLS: [ViewerControl; 1] = [ViewerControl::PlayPause];

const VIEWER_ZOOM_OPTIONS: [ViewerZoomOption; 9] = [
    ViewerZoomOption { label: "适合", scale: None },
    ViewerZoomOption { label: "10%", scale: Some(0.10) },
    ViewerZoomOption { label: "25%", scale: Some(0.25) },
    ViewerZoomOption { label: "50%", scale: Some(0.50) },
    ViewerZoomOption { label: "75%", scale: Some(0.75) },
    ViewerZoomOption { label: "100%", scale: Some(1.0) },
    ViewerZoomOption { label: "150%", scale: Some(1.5) },
    ViewerZoomOption { label: "200%", scale: Some(2.0) },
    ViewerZoomOption { label: "400%", scale: Some(4.0) },
];

const VIEWER_PREVIEW_QUALITY_OPTIONS: [ViewerPreviewQualityOption; 4] = [
    ViewerPreviewQualityOption { label: "1/1", scale: 1.0 },
    ViewerPreviewQualityOption { label: "1/2", scale: 0.5 },
    ViewerPreviewQualityOption { label: "1/4", scale: 0.25 },
    ViewerPreviewQualityOption { label: "1/8", scale: 0.125 },
];

fn viewer_zoom_option_selected(option: ViewerZoomOption, current: Option<f32>) -> bool {
    match (option.scale, current) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() <= 0.001,
        _ => false,
    }
}

fn preview_quality_label_for_scale(scale: f32) -> &'static str {
    if (scale - 1.0).abs() <= 0.001 {
        "1/1"
    } else if (scale - 0.5).abs() <= 0.001 {
        "1/2"
    } else if (scale - 0.25).abs() <= 0.001 {
        "1/4"
    } else {
        "1/8"
    }
}

fn default_viewer_control_action(control: ViewerControl) -> Action {
    match control {
        ViewerControl::MarkIn => Action::MarkInAtPlayhead,
        ViewerControl::MarkOut => Action::MarkOutAtPlayhead,
        ViewerControl::JumpStart => Action::GoToStart,
        ViewerControl::StepBack => Action::StepBack,
        ViewerControl::PlayPause => Action::TogglePlay,
        ViewerControl::StepForward => Action::StepForward,
        ViewerControl::JumpEnd => Action::GoToEnd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{make_event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_ui_core::widget::{DrawCommandEncoder, PointerCaptureRequest};
    use mondrian_ui_theme::ThemePreset;
    use std::cell::RefCell;

    #[derive(Default)]
    struct RecordingEncoder {
        rects: Vec<Rect>,
        rect_colors: Vec<Color>,
        rect_radii: Vec<f32>,
        lines: usize,
        triangles: usize,
        texts: Vec<String>,
        text_positions: Vec<Point>,
        rect_counts_at_text: Vec<usize>,
        raster_images: Vec<(String, Rect, u32, u32)>,
        external_textures: Vec<(String, Rect, Rect)>,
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
            self.rects.push(bounds);
            self.rect_colors.push(color);
            self.rect_radii.push(corner_radius);
        }
        fn draw_line(&mut self, _start: Point, _end: Point, _width: f32, _color: Color) {
            self.lines += 1;
        }
        fn draw_triangles(&mut self, vertices: &[Point], _color: Color) {
            self.triangles += vertices.len();
        }
        fn draw_text(&mut self, text: &str, _font_size: f32, position: Point, _color: Color) {
            self.texts.push(text.into());
            self.text_positions.push(position);
            self.rect_counts_at_text.push(self.rects.len());
        }
        fn draw_text_box(
            &mut self,
            text: &str,
            _font_size: f32,
            position: Point,
            _max_width: f32,
            _color: Color,
        ) {
            self.texts.push(text.into());
            self.text_positions.push(position);
            self.rect_counts_at_text.push(self.rects.len());
        }
        fn draw_raster_image(
            &mut self,
            key: &str,
            bounds: Rect,
            width: u32,
            height: u32,
            _color_space: mondrian_ui_core::RasterImageColorSpace,
            _rgba: Arc<[u8]>,
            _tint: Color,
        ) {
            self.raster_images.push((key.to_owned(), bounds, width, height));
        }
        fn draw_external_texture(&mut self, key: &str, bounds: Rect, uv_rect: Rect, _tint: Color) {
            self.external_textures.push((key.to_owned(), bounds, uv_rect));
        }
        fn push_translate(&mut self, _offset: glam::Vec2) {}
        fn pop_transform(&mut self) {}
    }

    fn rect_approx_eq(left: Rect, right: Rect) -> bool {
        (left.x - right.x).abs() < 0.001
            && (left.y - right.y).abs() < 0.001
            && (left.width - right.width).abs() < 0.001
            && (left.height - right.height).abs() < 0.001
    }

    fn has_rect(rects: &[Rect], wanted: Rect) -> bool {
        rects.iter().copied().any(|candidate| rect_approx_eq(candidate, wanted))
    }

    #[test]
    fn canvas_overlay_paints_only_with_the_matching_live_texture_layout() {
        struct Overlay(std::rc::Rc<Cell<u32>>);
        impl ViewerCanvasOverlay for Overlay {
            fn paint(
                &self,
                _ctx: &mut PaintContext<'_>,
                key: &str,
                geometry: ViewerPresentationGeometry,
            ) {
                assert_eq!(key, "overlay-picture");
                assert!(geometry.visible_rect.width > 0.0);
                self.0.set(self.0.get() + 1);
            }
        }

        let mut viewer = ViewerSurface::new("Demo", 1920, 1080).with_zoom_scale(Some(1.0));
        let bounds = Rect::new(0.0, 0.0, 500.0, 320.0);
        viewer.layout(bounds);
        let geometry = viewer.presentation_geometry(1.0).unwrap();
        let frame = ViewerExternalTextureFrame::new_spatial(
            "overlay-picture",
            1920,
            1080,
            geometry.presentation,
        )
        .unwrap();
        viewer = viewer.with_frame_content(ViewerFrameContent::ExternalTexture(frame));
        let calls = std::rc::Rc::new(Cell::new(0));
        viewer.set_canvas_overlay(Some(Box::new(Overlay(calls.clone()))));

        let mut encoder = RecordingEncoder::default();
        let theme = mondrian_ui_theme::current_theme();
        let mut ctx = PaintContext {
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: bounds,
            pixels_per_point: 1.0,
        };
        viewer.paint(&mut ctx);
        assert_eq!(calls.get(), 1);

        ctx.pixels_per_point = 2.0;
        viewer.paint(&mut ctx);
        assert_eq!(calls.get(), 1);
        ctx.pixels_per_point = 1.0;
        let raster = ViewerFrameImage::new(
            "overlay-picture",
            4,
            4,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            Arc::<[u8]>::from([255; 4 * 4 * 4]),
        )
        .unwrap();
        viewer = viewer.with_frame_content(ViewerFrameContent::Raster(raster));
        viewer.paint(&mut ctx);
        assert_eq!(calls.get(), 2);

        viewer.set_canvas_overlay(None);
        viewer.paint(&mut ctx);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn canvas_preserves_source_aspect_ratio() {
        let mut viewer = ViewerSurface::new("Demo", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));

        let canvas = viewer.canvas_rect();

        assert!((canvas.width - canvas.height * 16.0 / 9.0).abs() <= 1.0);
        assert!(canvas.x >= 16.0);
        assert!(canvas.y >= 14.0);
    }

    #[test]
    fn fixed_zoom_uses_source_pixel_scale_inside_viewport() {
        let mut viewer = ViewerSurface::new("Demo", 1920, 1080).with_zoom_scale(Some(0.25));
        viewer.layout(Rect::new(0.0, 0.0, 800.0, 500.0));

        let canvas = viewer.canvas_rect();
        let viewport = viewer.canvas_viewport_rect();

        assert!((canvas.width - 480.0).abs() < 0.001);
        assert!((canvas.height - 270.0).abs() < 0.001);
        assert!((canvas.center().x - viewport.center().x).abs() < 0.001);
        assert!((canvas.center().y - viewport.center().y).abs() < 0.001);
    }

    #[test]
    fn presentation_geometry_is_pixel_aligned_and_crops_fixed_zoom() {
        let mut viewer = ViewerSurface::new("Demo", 1920, 1080).with_zoom_scale(Some(1.0));
        viewer.layout(Rect::new(0.25, 0.5, 500.0, 320.0));

        let geometry = viewer.presentation_geometry(1.0).expect("visible presentation");
        let source = geometry.presentation.normalized_source_rect();

        assert_eq!(geometry.visible_rect.x.fract(), 0.0);
        assert_eq!(geometry.visible_rect.y.fract(), 0.0);
        assert_eq!(geometry.visible_rect.width.fract(), 0.0);
        assert_eq!(geometry.visible_rect.height.fract(), 0.0);
        assert_eq!(
            geometry.presentation.output_width,
            geometry.visible_rect.width as u32
        );
        assert_eq!(
            geometry.presentation.output_height,
            geometry.visible_rect.height as u32
        );
        assert!(source.x > 0.0 && source.y > 0.0);
        assert!(source.width < 1.0 && source.height < 1.0);
        for density in [1.25, 1.5, 2.0] {
            let scaled = viewer.presentation_geometry(density).expect("physical presentation");
            assert_eq!(scaled.canvas_rect, geometry.canvas_rect);
            assert_eq!(scaled.visible_rect, geometry.visible_rect);
            assert_eq!(scaled.presentation.normalized_source_rect(), source);
            assert_eq!(
                scaled.presentation.output_width,
                (geometry.visible_rect.width * density).round() as u32
            );
            assert_eq!(
                scaled.presentation.output_height,
                (geometry.visible_rect.height * density).round() as u32
            );
            assert_ne!(
                scaled.presentation.key_suffix(),
                geometry.presentation.key_suffix()
            );
        }
        for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::MAX] {
            assert!(viewer.presentation_geometry(invalid).is_none());
        }
    }

    #[test]
    fn paint_prioritizes_canvas_and_omits_normal_status_chrome() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_status("Playing")
            .with_resolution_label("1920x1080")
            .with_position_label("00:00:01:18")
            .with_duration_label("240 frames")
            .with_zoom_label("适合")
            .with_preview_quality_label("1/1")
            .playing(true);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(!encoder.texts.iter().any(|text| text == "Scene 01"));
        assert!(!encoder.texts.iter().any(|text| text == "Playing"));
        assert!(encoder.texts.iter().any(|text| text.contains("00:00:01:18")));
        assert!(!encoder.texts.iter().any(|text| text.contains("1920x1080")));
        assert!(!encoder.texts.iter().any(|text| text.contains("F42")));
        assert!(!encoder.texts.iter().any(|text| text.contains("240 frames")));
        assert!(encoder.texts.iter().any(|text| text.contains("适合")));
        assert!(encoder.texts.iter().any(|text| text.contains("1/1")));
        assert!(!encoder
            .rect_colors
            .iter()
            .any(|color| *color == mix_color(theme.colors.popover, theme.colors.primary, 0.18)));
        assert_eq!(encoder.lines, 0);
        assert!(encoder.rects.len() >= 12);
    }

    #[test]
    fn retained_viewer_exposes_reduced_raster_without_relabeling_author_quality() {
        let mut viewer = ViewerSurface::new("Scene 01", 3840, 2160)
            .with_position_label("F697")
            .with_preview_quality_label("1/1")
            .with_frame_content(ViewerFrameContent::ExternalTexture(
                ViewerExternalTextureFrame::new("recovered-frame", 960, 540)
                    .expect("reduced preview raster"),
            ));
        viewer.layout(Rect::new(0.0, 0.0, 800.0, 480.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        viewer.paint(&mut PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: viewer.bounds,
        });
        assert!(encoder.texts.iter().any(|text| text == "F697 · 960×540"));
        assert!(encoder.texts.iter().any(|text| text == "1/1"));

        viewer.set_playback_frame_content_state(
            "Paused",
            ViewerStatusTone::Neutral,
            "F698",
            false,
            Some(ViewerFrameContent::ExternalTexture(
                ViewerExternalTextureFrame::new("full-frame", 3840, 2160)
                    .expect("full preview raster"),
            )),
            None,
        );
        assert_eq!(viewer.metadata_text(), "F698");
        assert!(matches!(
            viewer.accessibility().and_then(|node| node.value),
            Some(AccessibilityValue::Viewer { frame_size: Some((3840, 2160)), .. })
        ));
        viewer.set_playback_frame_content_state(
            "Waiting",
            ViewerStatusTone::Neutral,
            "F699",
            false,
            None,
            None,
        );
        assert_eq!(viewer.metadata_text(), "F699");
        assert!(matches!(
            viewer.accessibility().and_then(|node| node.value),
            Some(AccessibilityValue::Viewer { frame_size: None, .. })
        ));
    }

    #[test]
    fn warning_in_transport_can_surface_preview_problems() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_status("Offline")
            .with_status_tone(ViewerStatusTone::Warning);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(encoder.texts.iter().any(|text| text == "Offline"));
    }

    #[test]
    fn transport_details_share_the_readout_anchor_and_retire_with_the_warning() {
        let mut viewer = ViewerSurface::new("Viewer", 16, 9)
            .with_status("Offline")
            .with_status_tone(ViewerStatusTone::Warning);
        viewer.layout(Rect::new(50., 70., 640., 320.));
        viewer.set_status_detail(Some("Missing map".into()));
        let anchor = viewer.accessibility_virtual_children()[0].bounds;
        assert_eq!(anchor, viewer.transport_readout_rect());
        assert_eq!(anchor.y + anchor.height, 390.);
        assert!(anchor.x + anchor.width < viewer.control_strip_rect().x);
        viewer.status_detail_open = true;
        let (panel, _) = viewer.status_detail_layout(&ThemePreset::Dark.build()).unwrap();
        assert_eq!(panel.x, anchor.x);
        assert!(panel.y >= 70. && panel.y + panel.height < anchor.y);
        viewer.set_playback_frame_content_state(
            "",
            ViewerStatusTone::Neutral,
            "",
            false,
            None,
            None,
        );
        assert!(!viewer.status_detail_open);
        assert!(viewer.accessibility_virtual_children().is_empty());
    }

    #[test]
    fn active_progress_stays_below_picture_and_collapses_to_percent() {
        let progress = "Processing effect · 38%";
        let bounds = Rect::new(0.0, 0.0, 900.0, 320.0);
        let theme = ThemePreset::Dark.build();
        let mut viewer = ViewerSurface::new("Viewer", 16, 9)
            .with_status(progress)
            .with_status_tone(ViewerStatusTone::Progress);
        viewer.layout(bounds);

        let paint_viewer = |viewer: &ViewerSurface| {
            let mut encoder = RecordingEncoder::default();
            viewer.paint(&mut PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: bounds,
            });
            encoder
        };
        let painted = paint_viewer(&viewer);
        let progress_text = painted.texts.iter().position(|text| text == progress).unwrap();
        let stage = painted
            .rects
            .iter()
            .position(|rect| *rect == viewer.canvas_viewport_rect())
            .unwrap();
        assert!(stage < painted.rect_counts_at_text[progress_text]);
        let viewport = viewer.canvas_viewport_rect();
        assert!(painted.text_positions[progress_text].y >= viewport.y + viewport.height);
        assert_eq!(
            viewer.transport_readout(48.0, theme.typography.small.font_size),
            "38%"
        );

        viewer.set_playback_frame_state(
            "Ready",
            ViewerStatusTone::Neutral,
            "F1",
            false,
            None,
            None,
        );
        let ready = paint_viewer(&viewer);
        assert!(!ready.texts.iter().any(|text| text == progress || text == "Ready"));
    }

    #[test]
    fn disabled_empty_viewer_paints_empty_message_without_frame() {
        let mut viewer = ViewerSurface::new("Viewer", 16, 9)
            .with_status("No sequence")
            .with_empty_message("未载入序列")
            .disabled();
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(encoder.raster_images.is_empty());
        assert!(!encoder.texts.iter().any(|text| text == "No sequence"));
        assert!(encoder.texts.iter().any(|text| text == "未载入序列"));
        assert_eq!(encoder.clip_pops, encoder.clips.len());
    }

    #[test]
    fn playback_frame_state_updates_empty_message() {
        let mut viewer = ViewerSurface::new("Viewer", 16, 9).with_empty_message("旧状态");

        viewer.set_playback_frame_state(
            "预览准备中",
            ViewerStatusTone::Warning,
            "00:00:00:00",
            true,
            None,
            Some("预览准备中".into()),
        );

        assert_eq!(viewer.empty_message.as_deref(), Some("预览准备中"));

        viewer.set_playback_frame_state(
            "就绪",
            ViewerStatusTone::Neutral,
            "00:00:00:00",
            false,
            None,
            None,
        );

        assert_eq!(viewer.empty_message, None);
    }

    #[test]
    fn safe_guides_are_drawn_inside_the_fitted_canvas() {
        let mut viewer = ViewerSurface::new("Viewer", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let canvas = viewer.canvas_rect();
        let action = canvas.inset(canvas.width * 0.05, canvas.height * 0.05);
        let title = canvas.inset(canvas.width * 0.10, canvas.height * 0.10);
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        for guide in [action, title] {
            assert!(guide.x > canvas.x);
            assert!(guide.y > canvas.y);
            assert!(guide.x + guide.width < canvas.x + canvas.width);
            assert!(guide.y + guide.height < canvas.y + canvas.height);
            assert!(has_rect(
                &encoder.rects,
                horizontal_stroke_rect(guide.y, guide.x, guide.width, 1.0)
            ));
            assert!(has_rect(
                &encoder.rects,
                horizontal_stroke_rect(guide.y + guide.height, guide.x, guide.width, 1.0)
            ));
            assert!(has_rect(
                &encoder.rects,
                vertical_stroke_rect(guide.x, guide.y, guide.height, 1.0)
            ));
            assert!(has_rect(
                &encoder.rects,
                vertical_stroke_rect(guide.x + guide.width, guide.y, guide.height, 1.0)
            ));
        }
    }

    #[test]
    fn disabled_builder_marks_surface_unavailable() {
        let viewer = ViewerSurface::new("Offline", 1920, 1080).disabled();

        assert!(!viewer.is_enabled());
    }

    #[test]
    fn viewer_accessibility_exposes_canvas_state_and_source_metadata() {
        let image = ViewerFrameImage::new(
            "frame:a11y",
            1,
            1,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            vec![255, 0, 0, 255],
        )
        .expect("valid frame");
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_frame_image(image)
            .with_zoom_scale(Some(0.5));
        viewer.focused = true;
        viewer.open_dropdown = Some(ViewerDropdown::Zoom);

        let node = viewer.accessibility().expect("viewer should expose accessibility metadata");

        assert_eq!(node.role, AccessibilityRole::Canvas);
        assert_eq!(node.name.as_deref(), Some("Scene 01"));
        assert!(node.state.focusable);
        assert!(node.state.focused);
        assert!(!node.state.disabled);
        assert_eq!(node.state.pressed, Some(false));
        assert_eq!(node.state.expanded, Some(true));
        assert_eq!(
            node.value,
            Some(AccessibilityValue::Viewer {
                source_width: 1920,
                source_height: 1080,
                frame_size: Some((1, 1)),
                zoom_scale: Some(0.5),
            })
        );
    }

    #[test]
    fn disabled_viewer_accessibility_is_not_focusable() {
        let viewer = ViewerSurface::new("Offline", 1920, 1080).disabled();
        let node = viewer.accessibility().expect("viewer should expose accessibility metadata");

        assert_eq!(node.role, AccessibilityRole::Canvas);
        assert!(!node.state.focusable);
        assert!(!node.state.focused);
        assert!(node.state.disabled);
        assert_eq!(
            node.value,
            Some(AccessibilityValue::Viewer {
                source_width: 1920,
                source_height: 1080,
                frame_size: None,
                zoom_scale: None,
            })
        );
    }

    #[test]
    fn transport_controls_dispatch_playback_actions() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        for control in [
            ViewerControl::JumpStart,
            ViewerControl::StepBack,
            ViewerControl::PlayPause,
            ViewerControl::StepForward,
            ViewerControl::JumpEnd,
        ] {
            let position = viewer.control_rect(control).center();
            assert_eq!(
                viewer.event(
                    &UiEvent::MouseDown {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                ),
                EventResult::Handled
            );
            assert_eq!(
                viewer.event(
                    &UiEvent::MouseUp {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                ),
                EventResult::Handled
            );
        }

        assert_eq!(
            actions.borrow().as_slice(),
            &[
                Action::GoToStart,
                Action::StepBack,
                Action::TogglePlay,
                Action::StepForward,
                Action::GoToEnd
            ]
        );
    }

    #[test]
    fn qualifier_picker_maps_the_pointer_back_to_source_and_rejects_outside_clicks() {
        let mut viewer = ViewerSurface::new("Sample", 1920, 1080);
        viewer.replace_sample_picker(Some(ViewerSamplePicker {
            sequence_from_source: [0., -0.5, 0.75, 0.5, 0., 0.25],
            allow_segment: false,
            action: Box::new(|position, end, modifiers| {
                assert_eq!(position, end);
                assert!(modifiers.alt && modifiers.shift);
                assert!((position[0] - 0.25).abs() < 1e-6);
                assert!((position[1] - 0.75).abs() < 1e-6);
                Action::DeselectAll
            }),
        }));
        viewer.layout(Rect::new(20., 40., 640., 480.));
        let canvas = viewer.canvas_rect();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        for u in [0.125, 0.375] {
            viewer.event(
                &UiEvent::MouseDown {
                    position: Point::new(canvas.x + u * canvas.width, canvas.y + u * canvas.height),
                    button: MouseButton::Left,
                    modifiers: Modifiers { alt: true, shift: true, ..Modifiers::none() },
                },
                &mut ctx,
            );
        }
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
        assert!(ctx.requests.pointer_capture.is_none());
    }

    #[test]
    fn qualifier_picker_captures_a_segment_until_release_and_cancels_on_focus_loss() {
        let mut viewer = ViewerSurface::new("Sample", 1920, 1080);
        viewer.replace_sample_picker(Some(ViewerSamplePicker {
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
            allow_segment: true,
            action: Box::new(|start, end, modifiers| {
                assert!(modifiers.alt && modifiers.ctrl);
                assert!((start[0] - 0.25).abs() < 1e-5 && (end[0] - 0.75).abs() < 1e-5);
                Action::DeselectAll
            }),
        }));
        viewer.layout(Rect::new(20., 40., 640., 480.));
        let canvas = viewer.canvas_rect();
        let point =
            |x: f32| Point::new(canvas.x + x * canvas.width, canvas.y + 0.5 * canvas.height);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let down = UiEvent::MouseDown {
            position: point(0.25),
            button: MouseButton::Left,
            modifiers: Modifiers { alt: true, ctrl: true, ..Modifiers::none() },
        };
        let up = UiEvent::MouseUp {
            position: point(0.75),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        viewer.event(&down, &mut ctx);
        viewer.event(&UiEvent::FocusLost, &mut ctx);
        viewer.event(&up, &mut ctx);
        assert!(actions.borrow().is_empty());
        viewer.event(&down, &mut ctx);
        assert!(viewer.sample_drag.is_some());
        assert!(actions.borrow().is_empty());
        viewer.event(&up, &mut ctx);
        assert!(viewer.sample_drag.is_none());
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
    }

    #[test]
    fn power_window_rotated_reflection_drags_the_original_rectangle_corner() {
        use std::rc::Rc;
        let edits = Rc::new(RefCell::new(Vec::new()));
        let captured = edits.clone();
        let mut viewer = ViewerSurface::new("Reflected", 1920, 1080)
            .with_power_window(ViewerPowerWindow {
                sequence_from_source: [0., -0.4, 0.8, -0.5, 0., 0.75],
                shape: ViewerPowerWindowShape::Rectangle {
                    x: 0.25,
                    y: 0.25,
                    width: 0.25,
                    height: 0.25,
                    corner_radius: 0.03,
                },
                editable: true,
            })
            .on_power_window_edit(move |shape| {
                captured.borrow_mut().push(shape);
                Action::DeselectAll
            });
        viewer.layout(Rect::new(30., 70., 800., 520.));
        let canvas = viewer.canvas_rect();
        let screen = |x, y| Point::new(canvas.x + x * canvas.width, canvas.y + y * canvas.height);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let down = |position| UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        viewer.event(&down(screen(0.25, 0.25)), &mut ctx);
        assert!(ctx.requests.pointer_capture.is_none());
        viewer.event(&down(screen(0.7, 0.625)), &mut ctx);
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Capture(viewer.id()))
        );
        let end = screen(0.75, 0.6875);
        viewer.event(
            &UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert!(edits.borrow().is_empty());
        viewer.event(
            &UiEvent::MouseUp {
                position: end,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
        let ViewerPowerWindowShape::Rectangle { x, y, width, height, corner_radius } =
            edits.borrow()[0].clone()
        else {
            panic!("must preserve the source shape type")
        };
        assert!((x - 0.125).abs() < 1e-6 && (y - 0.125).abs() < 1e-6);
        assert!((width - 0.375).abs() < 1e-6 && (height - 0.375).abs() < 1e-6);
        assert_eq!(corner_radius, 0.03);
    }

    #[test]
    fn power_window_drag_captures_pointer_and_dispatches_once_on_release() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_power_window(ViewerPowerWindow {
                sequence_from_source: [1., 0., 0., 0., 1., 0.],
                shape: ViewerPowerWindowShape::Rectangle {
                    x: 0.2,
                    y: 0.2,
                    width: 0.4,
                    height: 0.4,
                    corner_radius: 0.05,
                },
                editable: true,
            })
            .on_power_window_edit(|_| Action::DeselectAll);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let canvas = viewer.canvas_rect();
        let start = Point::new(
            canvas.x + canvas.width * 0.4,
            canvas.y + canvas.height * 0.4,
        );
        let end = Point::new(start.x + 24.0, start.y + 12.0);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position: start,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Capture(viewer.id()))
        );
        ctx.requests.pointer_capture = None;
        assert_eq!(
            viewer.event(
                &UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert!(
            actions.borrow().is_empty(),
            "drag preview must not author intermediate actions"
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position: end,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Release(viewer.id()))
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
    }

    #[test]
    fn power_window_selection_moves_only_selected_anchors_and_drops_stale_capture() {
        use std::rc::Rc;

        let anchor = |position| ViewerPowerWindowBezierPoint {
            position,
            control_in: [0.0, 0.0],
            control_out: [0.01, 0.01],
        };
        let initial = vec![anchor([0.2, 0.2]), anchor([0.5, 0.3]), anchor([0.8, 0.8])];
        let window = ViewerPowerWindow {
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
            shape: ViewerPowerWindowShape::Bezier { points: initial.clone(), closed: true },
            editable: true,
        };
        for mode in [
            ViewerMaskSelectionMode::Rectangle,
            ViewerMaskSelectionMode::Lasso,
        ] {
            let commits = Rc::new(RefCell::new(Vec::new()));
            let committed_shapes = Rc::clone(&commits);
            let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
                .with_power_window(window.clone())
                .with_mask_selection_mode(mode)
                .on_power_window_edit(move |shape| {
                    committed_shapes.borrow_mut().push(shape);
                    Action::DeselectAll
                });
            viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
            let canvas = viewer.canvas_rect();
            let at = |x, y| Point::new(canvas.x + canvas.width * x, canvas.y + canvas.height * y);
            let actions = RefCell::new(Vec::new());
            let dispatch = |action| actions.borrow_mut().push(action);
            let mut focus = DummyFocus;
            let mut shortcut = DummyShortcut;
            let mut tooltip = DummyTooltip;
            let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
            let shift = Modifiers { shift: true, ..Modifiers::none() };
            let down = |position, modifiers| UiEvent::MouseDown {
                position,
                modifiers,
                button: MouseButton::Left,
            };
            let movement = |position, modifiers| UiEvent::MouseMove { position, modifiers };
            let up = |position, modifiers| UiEvent::MouseUp {
                position,
                modifiers,
                button: MouseButton::Left,
            };
            let none = Modifiers::none();

            viewer.event(&down(at(0.12, 0.12), shift), &mut ctx);
            assert_eq!(
                ctx.requests.pointer_capture,
                Some(PointerCaptureRequest::Capture(viewer.id()))
            );
            if mode == ViewerMaskSelectionMode::Lasso {
                for position in [at(0.65, 0.12), at(0.65, 0.42), at(0.12, 0.42)] {
                    viewer.event(&movement(position, shift), &mut ctx);
                }
                viewer.event(&up(at(0.12, 0.12), shift), &mut ctx);
            } else {
                viewer.event(&up(at(0.65, 0.42), shift), &mut ctx);
            }
            assert_eq!(
                ctx.requests.pointer_capture,
                Some(PointerCaptureRequest::Release(viewer.id()))
            );
            assert_eq!(viewer.selected_power_window_anchors(), Some(&[0, 1][..]));
            assert!(actions.borrow().is_empty());

            viewer.event(&down(at(0.2, 0.2), none), &mut ctx);
            viewer.event(&movement(at(0.25, 0.26), none), &mut ctx);
            assert!(actions.borrow().is_empty());
            viewer.event(&up(at(0.3, 0.28), none), &mut ctx);
            assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
            let shapes = commits.borrow();
            let [ViewerPowerWindowShape::Bezier { points, closed: true }] = shapes.as_slice()
            else {
                panic!("expected a single closed path edit");
            };
            for (point, original) in points[..2].iter().zip(&initial) {
                assert!((point.position[0] - original.position[0] - 0.1).abs() < 1.0e-6);
                assert!((point.position[1] - original.position[1] - 0.08).abs() < 1.0e-6);
                assert_eq!(point.control_in, original.control_in);
                assert_eq!(point.control_out, original.control_out);
            }
            assert_eq!(points[2], initial[2]);
            drop(shapes);

            viewer.event(&down(at(0.3, 0.28), none), &mut ctx);
            assert_eq!(
                ctx.requests.pointer_capture,
                Some(PointerCaptureRequest::Capture(viewer.id()))
            );
            viewer.replace_power_window_projection(Some((
                ViewerPowerWindow { editable: false, ..window.clone() },
                Box::new(|_| Action::DeselectAll),
            )));
            ctx.requests.pointer_capture = None;
            viewer.event(&up(at(0.4, 0.4), none), &mut ctx);
            assert_eq!(
                ctx.requests.pointer_capture,
                Some(PointerCaptureRequest::Release(viewer.id()))
            );
            assert_eq!(viewer.selected_power_window_anchors(), Some(&[][..]));
            assert_eq!(actions.borrow().len(), 1);
        }
    }

    #[test]
    fn alt_click_on_bezier_segment_commits_one_insert_without_pointer_capture() {
        let point = |x| ViewerPowerWindowBezierPoint {
            position: [x, 0.5],
            control_in: [0.0, 0.0],
            control_out: [0.0, 0.0],
        };
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_power_window(ViewerPowerWindow {
                sequence_from_source: [1., 0., 0., 0., 1., 0.],
                shape: ViewerPowerWindowShape::Bezier {
                    points: vec![point(0.2), point(0.8)],
                    closed: false,
                },
                editable: true,
            })
            .on_power_window_edit(|_| Action::DeselectAll);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let canvas = viewer.canvas_rect();
        let insertion = Point::new(
            canvas.x + canvas.width * 0.5,
            canvas.y + canvas.height * 0.5,
        );
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position: insertion,
                    button: MouseButton::Left,
                    modifiers: Modifiers { alt: true, ..Modifiers::none() },
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
        assert_eq!(ctx.requests.pointer_capture, None);
    }

    #[test]
    fn reshape_correspondence_insert_shift_drag_and_cancel_use_projected_arcs() {
        use correspondence::{ViewerContourVertex, ViewerCorrespondence};
        use mondrian_core::MaskCorrespondencePoints;
        use std::rc::Rc;

        let transform = ViewerClipTransform {
            frame_extent: [100.; 2],
            position: [50.; 2],
            scale: [1.; 2],
            rotation_degrees: 90.,
            anchor: [50.; 2],
            editable: true,
        };
        let path: Arc<[_]> = [[10., 10.], [90., 10.], [90., 90.], [10., 90.], [10., 10.]]
            .into_iter()
            .enumerate()
            .map(|(i, local)| ViewerContourVertex { local, arc: i as f64 / 4. })
            .collect();
        let mut viewer = ViewerSurface::new("Pairs", 100, 100)
            .with_clip_transform(transform)
            .on_clip_transform_edit(|_| panic!("unexpected transform gesture"));
        viewer.layout(Rect::new(0., 0., 500., 420.));
        let edits = Rc::new(RefCell::new(Vec::<MaskCorrespondencePoints>::new()));
        let project = |viewer: &mut ViewerSurface, points| {
            let recorded = edits.clone();
            let model = ViewerCorrespondence {
                transform,
                paths: [path.clone(), path.clone()],
                points,
            };
            viewer.replace_correspondence_projection(Some((
                model,
                Box::new(move |value| {
                    recorded.borrow_mut().push(value);
                    Action::DeselectAll
                }),
            )));
        };
        project(&mut viewer, MaskCorrespondencePoints::default());
        let canvas = viewer.canvas_rect();
        let start = Point::new(canvas.x + 0.9 * canvas.width, canvas.center().y);
        let end = Point::new(canvas.center().x, canvas.y + 0.9 * canvas.height);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let down = UiEvent::MouseDown {
            position: start,
            button: MouseButton::Left,
            modifiers: Modifiers { shift: true, ..Modifiers::none() },
        };
        let up = |position| UiEvent::MouseUp {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert_eq!(viewer.event(&down, &mut ctx), EventResult::Handled);
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Capture(viewer.id()))
        );
        assert!(actions.borrow().is_empty());
        viewer.event(&up(start), &mut ctx);
        let initial = edits.borrow()[0].clone();
        assert!((initial.points()[0].source - 0.125).abs() < 1e-6);
        project(&mut viewer, initial.clone());
        viewer.event(&down, &mut ctx);
        viewer.event(
            &UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
            &mut ctx,
        );
        viewer.event(
            &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Release(viewer.id()))
        );
        viewer.event(&up(end), &mut ctx);
        assert_eq!(actions.borrow().len(), 1);
        viewer.event(&down, &mut ctx);
        viewer.event(&up(end), &mut ctx);
        assert_eq!(actions.borrow().len(), 2);
        let point = edits.borrow()[1].points()[0];
        assert_eq!(point.id, initial.points()[0].id);
        assert_eq!(point.source, initial.points()[0].source);
        assert!((point.destination - 0.375).abs() < 1e-6);
    }

    #[test]
    fn clip_transform_escape_cancels_preview_and_release_commits_once() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_clip_transform(ViewerClipTransform {
                frame_extent: [1920.0, 1080.0],
                position: [0.0, 0.0],
                scale: [1.0, 1.0],
                rotation_degrees: 0.0,
                anchor: [0.0, 0.0],
                editable: true,
            })
            .on_clip_transform_edit(|_| Action::DeselectAll);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let start = viewer.canvas_rect().center();
        let end = Point::new(start.x + 20.0, start.y + 10.0);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        let down = UiEvent::MouseDown {
            position: start,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert_eq!(viewer.event(&down, &mut ctx), EventResult::Handled);
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Capture(viewer.id()))
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert!(actions.borrow().is_empty());
        assert_eq!(
            viewer.event(
                &UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Release(viewer.id()))
        );
        assert!(actions.borrow().is_empty());

        assert_eq!(viewer.event(&down, &mut ctx), EventResult::Handled);
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position: end,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::DeselectAll]);
    }

    #[test]
    fn custom_control_mapper_overrides_default_actions() {
        let mut viewer =
            ViewerSurface::new("Scene 01", 1920, 1080).on_control(|control| match control {
                ViewerControl::PlayPause => Action::SaveProject,
                _ => Action::Pause,
            });
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.control_rect(ViewerControl::PlayPause).center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[Action::SaveProject]);
    }

    #[test]
    fn preview_quality_reduction_keeps_the_requested_menu_item_checked() {
        let mut viewer =
            ViewerSurface::new("Scene", 3840, 2160).with_preview_quality("1/1", Some("1/2"));
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        assert_eq!(viewer.preview_quality_label, "↓1/2");
        assert_eq!(
            viewer.preview_quality_row(VIEWER_PREVIEW_QUALITY_OPTIONS[0]),
            ("1/1 → 1/2", true)
        );
        assert_eq!(
            viewer.preview_quality_row(VIEWER_PREVIEW_QUALITY_OPTIONS[1]),
            ("1/2", false)
        );
        let restored = viewer.with_preview_quality_label("1/1");
        assert_eq!(restored.preview_quality_label, "1/1");
        assert_eq!(
            restored.preview_quality_row(VIEWER_PREVIEW_QUALITY_OPTIONS[0]),
            ("1/1", true)
        );
    }

    #[test]
    fn preview_quality_chip_opens_dropdown_and_option_dispatches_custom_action() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_preview_quality_label("1/2")
            .on_preview_quality(|scale| {
                if (scale - 0.25).abs() <= f32::EPSILON {
                    Action::SaveProject
                } else {
                    Action::DeselectAll
                }
            });
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.preview_quality_rect().center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[]);
        assert_eq!(viewer.open_dropdown, Some(ViewerDropdown::PreviewQuality));
        let option = viewer.dropdown_row_rect(ViewerDropdown::PreviewQuality, 2).center();
        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position: option,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position: option,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[Action::SaveProject]);
    }

    #[test]
    fn pinch_on_canvas_scales_proportionally_but_transport_wheel_never_zooms() {
        let mut viewer =
            ViewerSurface::new("Test", 1920, 1080)
                .with_zoom_scale(Some(0.5))
                .on_zoom(|scale| {
                    assert!((scale.expect("explicit scale") - 0.625).abs() < 0.0001);
                    Action::SaveProject
                });
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let wheel = |position, modifiers| UiEvent::MouseWheel {
            position,
            delta: -100.0 * 1.25_f32.ln(),
            modifiers,
        };
        let center = viewer.canvas_viewport_rect().center();
        viewer.event(
            &wheel(viewer.zoom_rect().center(), Modifiers::ctrl()),
            &mut ctx,
        );
        viewer.event(&wheel(center, Modifiers::none()), &mut ctx);
        assert!(actions.borrow().is_empty());
        assert_eq!(
            viewer.event(&wheel(center, Modifiers::ctrl()), &mut ctx),
            EventResult::Handled
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::SaveProject]);
    }

    #[test]
    fn zoom_chip_opens_dropdown_and_option_dispatches_custom_action() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_zoom_label("适合")
            .on_zoom(|scale| {
                if scale == Some(1.0) {
                    Action::SaveProject
                } else {
                    Action::DeselectAll
                }
            });
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.zoom_rect().center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[]);
        assert_eq!(viewer.open_dropdown, Some(ViewerDropdown::Zoom));
        let option = viewer.dropdown_row_rect(ViewerDropdown::Zoom, 5).center();
        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position: option,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position: option,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[Action::SaveProject]);
    }

    #[test]
    fn viewer_dropdown_uses_menu_checkmark_geometry() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080).with_zoom_label("适合");
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        viewer.open_dropdown = Some(ViewerDropdown::Zoom);
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 800.0, 600.0),
        };

        viewer.paint_overlay(&mut ctx);

        assert!(
            encoder.lines >= 2,
            "selected viewer dropdown option should paint the shared menu checkmark lines"
        );
        assert!(
            !encoder.texts.iter().any(|text| text == "✓"),
            "viewer dropdown should not use a text glyph checkmark"
        );
    }

    #[test]
    fn viewer_dropdown_label_starts_after_reserved_check_lane() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_zoom_label("100%")
            .with_fit_label("Fit");
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        viewer.open_dropdown = Some(ViewerDropdown::Zoom);
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 800.0, 600.0),
        };

        viewer.paint_overlay(&mut ctx);

        let visual = MenuVisualTokens::from_theme(&theme);
        let row = viewer.dropdown_row_rect(ViewerDropdown::Zoom, 0);
        let expected_x = row.x + visual.row_padding_x + visual.row_icon_size + visual.row_icon_gap;
        let index = encoder
            .texts
            .iter()
            .position(|text| text == "Fit")
            .expect("zoom option label should be painted");
        assert!(encoder.text_positions[index].x >= expected_x);
    }

    #[test]
    fn focus_lost_closes_open_viewer_dropdown_without_dispatching() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_zoom_label("适合")
            .on_zoom(|_| Action::SaveProject);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.zoom_rect().center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(viewer.open_dropdown, Some(ViewerDropdown::Zoom));
        assert!(viewer.hovered_zoom);
        ctx.requests.repaint = false;

        assert_eq!(
            viewer.event(&UiEvent::FocusLost, &mut ctx),
            EventResult::Handled
        );

        assert!(ctx.requests.repaint);
        assert_eq!(viewer.open_dropdown, None);
        assert_eq!(viewer.hovered_dropdown_index, None);
        assert_eq!(viewer.pressed_dropdown_index, None);
        assert!(!viewer.hovered_zoom);
        assert!(!viewer.focused);
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn optional_viewer_chips_without_actions_do_not_dispatch_noop() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_zoom_label("适合")
            .with_preview_quality_label("1/2");
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        for position in [
            viewer.zoom_rect().center(),
            viewer.preview_quality_rect().center(),
        ] {
            assert_eq!(
                viewer.event(
                    &UiEvent::MouseDown {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                ),
                EventResult::Handled
            );
            assert_eq!(
                viewer.event(
                    &UiEvent::MouseUp {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    },
                    &mut ctx,
                ),
                EventResult::Handled
            );
        }

        assert!(actions.borrow().is_empty());
        assert!(viewer.open_dropdown.is_some());
    }

    #[test]
    fn narrow_viewer_collapses_transport_controls() {
        let mut viewer = ViewerSurface::new("Narrow", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 90.0, 120.0));

        assert_eq!(viewer.visible_controls(), &[ViewerControl::PlayPause]);
        assert_eq!(
            viewer.control_at(viewer.control_rect(ViewerControl::MarkIn).center()),
            None
        );
        assert_eq!(
            viewer.control_at(viewer.control_rect(ViewerControl::PlayPause).center()),
            Some(ViewerControl::PlayPause)
        );
        assert!(viewer.control_strip_rect().x >= 0.0);
        assert!(
            viewer.control_strip_rect().x + viewer.control_strip_rect().width
                <= viewer.bounds.width
        );
    }

    #[test]
    fn disabled_viewer_transport_controls_ignore_input() {
        let mut viewer = ViewerSurface::new("Offline", 1920, 1080).disabled();
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.control_rect(ViewerControl::PlayPause).center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Ignored
        );

        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn viewer_keyboard_controls_dispatch_when_focused() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
            EventResult::Handled
        );
        for key in [
            KeyCode::I,
            KeyCode::O,
            KeyCode::Home,
            KeyCode::Left,
            KeyCode::Space,
            KeyCode::Right,
            KeyCode::End,
        ] {
            assert_eq!(
                viewer.event(
                    &UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                    &mut ctx,
                ),
                EventResult::Handled
            );
        }

        assert_eq!(
            actions.borrow().as_slice(),
            &[
                Action::MarkInAtPlayhead,
                Action::MarkOutAtPlayhead,
                Action::GoToStart,
                Action::StepBack,
                Action::TogglePlay,
                Action::StepForward,
                Action::GoToEnd
            ]
        );
    }

    #[test]
    fn viewer_keyboard_ignores_without_focus_or_with_modifiers() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Ignored
        );
        assert_eq!(
            viewer.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::ctrl() },
                &mut ctx,
            ),
            EventResult::Ignored
        );

        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn viewer_canvas_click_focuses_without_dispatching_transport_action() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let position = viewer.canvas_rect().center();

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            viewer.event(
                &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(actions.borrow().as_slice(), &[Action::TogglePlay]);
    }

    #[test]
    fn viewer_focus_lost_clears_pressed_chrome_and_repaints() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.control_rect(ViewerControl::PlayPause).center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        ctx.requests.repaint = false;

        assert_eq!(
            viewer.event(&UiEvent::FocusLost, &mut ctx),
            EventResult::Handled
        );

        assert!(ctx.requests.repaint);
        assert_eq!(viewer.pressed_control, None);
        assert_eq!(viewer.hovered_control, None);
        assert!(!viewer.focused);
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn disabled_viewer_next_event_clears_pressed_chrome_and_repaints() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.control_rect(ViewerControl::PlayPause).center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        viewer.enabled = false;
        ctx.requests.repaint = false;

        assert_eq!(
            viewer.event(
                &UiEvent::MouseMove { position, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Ignored
        );

        assert!(ctx.requests.repaint);
        assert_eq!(viewer.pressed_control, None);
        assert_eq!(viewer.hovered_control, None);
        assert!(!viewer.focused);
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn disabling_viewer_builder_cancels_pending_control_press() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let position = viewer.control_rect(ViewerControl::PlayPause).center();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            viewer.event(
                &UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(viewer.pressed_control, Some(ViewerControl::PlayPause));

        viewer = viewer.enabled(false);
        assert_eq!(viewer.pressed_control, None);
        assert_eq!(viewer.hovered_control, None);
        assert!(!viewer.focused);

        viewer = viewer.enabled(true);
        assert_eq!(
            viewer.event(
                &UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Ignored
        );
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn disabled_viewer_does_not_participate_in_focus() {
        let mut viewer = ViewerSurface::new("Offline", 1920, 1080).disabled();
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert!(!viewer.can_focus());
        assert_eq!(
            viewer.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
            EventResult::Ignored
        );

        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn playing_viewer_paints_pause_transport_icon() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080).playing(true);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(
            encoder.triangles >= 12,
            "jump and step buttons should paint geometric triangles"
        );
        assert!(
            encoder.rects.len() >= 18,
            "playing transport should add pause-bar geometry"
        );
    }

    #[test]
    fn viewer_transport_omits_mark_in_out_buttons() {
        let mut viewer = ViewerSurface::new("Viewer", 1920, 1080);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));

        assert!(!viewer.visible_controls().contains(&ViewerControl::MarkIn));
        assert!(!viewer.visible_controls().contains(&ViewerControl::MarkOut));
        assert_eq!(
            viewer.control_at(viewer.control_rect(ViewerControl::MarkIn).center()),
            None
        );
        assert_eq!(
            viewer.control_at(viewer.control_rect(ViewerControl::MarkOut).center()),
            None
        );
    }

    #[test]
    fn frame_image_rejects_invalid_rgba_payloads() {
        assert!(ViewerFrameImage::new(
            "bad",
            2,
            2,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            vec![255; 15],
        )
        .is_none());
        assert!(ViewerFrameImage::new(
            "empty",
            0,
            2,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            Vec::<u8>::new(),
        )
        .is_none());
    }

    #[test]
    fn external_texture_frame_rejects_invalid_identity() {
        assert!(ViewerExternalTextureFrame::new("", 1920, 1080).is_none());
        assert!(ViewerExternalTextureFrame::new("viewer.preview", 0, 1080).is_none());
        assert!(ViewerExternalTextureFrame::new("viewer.preview", 1920, 0).is_none());
    }

    #[test]
    fn paint_draws_preview_frame_inside_canvas_clip() {
        let image = ViewerFrameImage::new(
            "preview:42",
            2,
            2,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            vec![255; 16],
        )
        .expect("valid preview image");
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080).with_frame_image(image);
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let canvas = viewer.canvas_rect();
        let viewport = viewer.canvas_viewport_rect();
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert_eq!(
            encoder.raster_images,
            vec![("preview:42".to_owned(), canvas, 2, 2)]
        );
        let mut checker_dark = theme.colors.checkerboard_dark;
        checker_dark.a *= 0.28;
        assert!(encoder.rect_colors.contains(&theme.colors.viewer_stage));
        assert!(encoder.rect_colors.contains(&checker_dark));
        assert!(encoder.rect_colors.contains(&theme.colors.viewer_content));
        assert!(
            encoder.clips.contains(&viewport),
            "preview image must be clipped to the viewer viewport"
        );
        assert!(
            encoder.clips.contains(&canvas),
            "preview image must also be clipped to the sequence canvas"
        );
        assert!(
            encoder
                .rects
                .iter()
                .zip(encoder.rect_radii.iter())
                .any(|(rect, radius)| *rect == canvas && *radius == 0.0),
            "sequence canvas should be painted as a straight-edged rectangle"
        );
        assert_eq!(encoder.clip_pops, encoder.clips.len());
    }

    #[test]
    fn gallery_split_paints_frozen_raster_over_gpu_current_with_exact_clip() {
        let current = ViewerExternalTextureFrame::new("viewer.current", 1920, 1080)
            .expect("current GPU frame");
        let reference = ViewerFrameImage::new(
            "gallery.reference",
            1920,
            1080,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            vec![128; 1920 * 1080 * 4],
        )
        .expect("reference raster");
        let mut viewer = ViewerSurface::new("Compare", 1920, 1080)
            .with_frame_content(ViewerFrameContent::ExternalTexture(current))
            .with_comparison_reference(ViewerComparisonReference {
                frame: reference,
                layout: ViewerComparisonLayout::SplitVertical,
            });
        let bounds = Rect::new(0.0, 0.0, 500.0, 320.0);
        viewer.layout(bounds);
        let canvas = viewer.canvas_rect();
        let expected_reference_clip =
            Rect::new(canvas.x, canvas.y, canvas.width * 0.5, canvas.height);
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        viewer.paint(&mut PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: bounds,
        });

        assert_eq!(encoder.external_textures.len(), 1);
        assert_eq!(
            encoder.raster_images,
            vec![("gallery.reference".to_owned(), canvas, 1920, 1080)]
        );
        assert!(encoder.clips.contains(&expected_reference_clip));
        assert!(encoder.rects.iter().any(|rect| {
            (rect.x - (canvas.x + canvas.width * 0.5 - 0.5)).abs() < f32::EPSILON
                && rect.width == 1.0
                && rect.height == canvas.height
        }));
    }

    #[test]
    fn transparency_background_retains_the_viewer_content_token_in_both_themes() {
        for preset in ThemePreset::ALL {
            let theme = preset.build();
            let [content, _, _] = ViewerCanvasBackground::Checkerboard.paint_colors(&theme);
            assert_eq!(content, theme.colors.viewer_content);
            let [black, _, _] = ViewerCanvasBackground::Black.paint_colors(&theme);
            assert_eq!(black, Color::BLACK);
        }
    }

    #[test]
    fn empty_enabled_viewer_paints_the_selected_transparency_background() {
        let bounds = Rect::new(0.0, 0.0, 500.0, 320.0);
        let theme = ThemePreset::Dark.build();

        let mut checker = ViewerSurface::new("Empty", 1920, 1080);
        checker.layout(bounds);
        let mut checker_encoder = RecordingEncoder::default();
        checker.paint(&mut PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut checker_encoder,
            theme: &theme,
            clip_rect: bounds,
        });
        let mut checker_dark = theme.colors.checkerboard_dark;
        checker_dark.a *= 0.28;
        assert!(checker_encoder.rect_colors.contains(&checker_dark));
        assert!(checker_encoder.raster_images.is_empty());
        assert!(checker_encoder.external_textures.is_empty());

        let mut black = ViewerSurface::new("Empty", 1920, 1080)
            .with_canvas_background(ViewerCanvasBackground::Black);
        black.layout(bounds);
        let mut black_encoder = RecordingEncoder::default();
        black.paint(&mut PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut black_encoder,
            theme: &theme,
            clip_rect: bounds,
        });
        assert!(black_encoder.rect_colors.contains(&Color::BLACK));
        assert!(!black_encoder.rect_colors.contains(&checker_dark));
    }

    #[test]
    fn paint_draws_external_texture_frame_inside_canvas_clip() {
        let frame = ViewerExternalTextureFrame::new("viewer.preview.gpu", 1920, 1080)
            .expect("valid external texture frame");
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080)
            .with_frame_content(ViewerFrameContent::ExternalTexture(frame));
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let canvas = viewer.canvas_rect();
        let viewport = viewer.canvas_viewport_rect();
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(encoder.raster_images.is_empty());
        assert_eq!(
            encoder.external_textures,
            vec![(
                "viewer.preview.gpu".to_owned(),
                canvas,
                Rect::new(0.0, 0.0, 1.0, 1.0)
            )]
        );
        assert!(
            encoder.clips.contains(&viewport),
            "external texture must be clipped to the viewer viewport"
        );
        assert!(
            encoder.clips.contains(&canvas),
            "external texture must also be clipped to the sequence canvas"
        );
    }

    #[test]
    fn spatial_external_texture_requires_exact_current_geometry() {
        let mut viewer = ViewerSurface::new("Scene 01", 1920, 1080).with_zoom_scale(Some(1.0));
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let geometry = viewer.presentation_geometry(1.0).expect("visible presentation");
        let frame = ViewerExternalTextureFrame::new_spatial(
            "viewer.preview.spatial",
            1920,
            1080,
            geometry.presentation,
        )
        .expect("spatial frame");
        assert_eq!((frame.width, frame.height), (1920, 1080));
        viewer.frame_content = Some(ViewerFrameContent::ExternalTexture(frame));
        assert!(
            !viewer.metadata_text().contains('×'),
            "Viewer crop is not a reduced Preview raster"
        );
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);
        assert_eq!(
            encoder.external_textures,
            vec![(
                "viewer.preview.spatial".to_owned(),
                geometry.visible_rect,
                Rect::new(0.0, 0.0, 1.0, 1.0),
            )]
        );

        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 2.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };
        viewer.paint(&mut ctx);
        assert!(
            encoder.external_textures.is_empty(),
            "old density must not be reused"
        );
        let scaled = viewer.presentation_geometry(2.0).expect("Retina presentation");
        viewer.frame_content = Some(ViewerFrameContent::ExternalTexture(
            ViewerExternalTextureFrame::new_spatial(
                "viewer.preview.retina",
                1920,
                1080,
                scaled.presentation,
            )
            .expect("Retina frame"),
        ));
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 2.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };
        viewer.paint(&mut ctx);
        assert_eq!(encoder.external_textures.len(), 1);

        viewer.layout(Rect::new(0.0, 0.0, 600.0, 360.0));
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 2.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 600.0, 360.0),
        };
        viewer.paint(&mut ctx);
        assert!(encoder.external_textures.is_empty());
    }

    #[test]
    fn disabled_viewer_does_not_draw_preview_frame() {
        let image = ViewerFrameImage::new(
            "preview:disabled",
            2,
            2,
            mondrian_ui_core::RasterImageColorSpace::Srgb,
            vec![255; 16],
        )
        .expect("valid preview image");
        let mut viewer =
            ViewerSurface::new("Scene 01", 1920, 1080).with_frame_image(image).disabled();
        viewer.layout(Rect::new(0.0, 0.0, 500.0, 320.0));
        let theme = ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 500.0, 320.0),
        };

        viewer.paint(&mut ctx);

        assert!(encoder.raster_images.is_empty());
        assert!(encoder.external_textures.is_empty());
    }
}
