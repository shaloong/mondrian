//! Widget 基础 trait
//!
//! 所有 UI 控件的统一接口。
//!
//! ## 生命周期
//!
//! 1. `measure(constraint)` → 返回期望尺寸（纯计算，无副作用）
//! 2. `layout(bounds)` → 给定最终区域，计算子节点位置
//! 3. `event(event, ctx)` → 处理输入（可产生副作用如 dispatch Action）
//! 4. `paint(ctx)` → 发出绘制命令（纯读操作）
//!
//! 步骤 1-2 在布局阶段执行；步骤 3-4 在每帧执行。

use crate::focus::FocusManager;
use crate::shortcut::ShortcutManager;
use crate::tooltip::TooltipManager;
use crate::types::*;
use crate::CornerRadii;
use mondrian_editor_state::state::PanelKind;
use mondrian_editor_state::Action;
use mondrian_platform_core::PlatformService;
use mondrian_ui_theme::Theme;
use std::sync::Arc;

/// Pointer capture requested by a widget during event handling.
///
/// Capture keeps pointer move/up events flowing to the requesting widget until
/// it explicitly releases capture or the router clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerCaptureRequest {
    Capture(WidgetId),
    Release(WidgetId),
    Clear,
}

/// Internal drag lifecycle requested by a widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragRequest {
    Begin(DragPayload),
    Cancel,
}

/// Input method state requested by a focused text widget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImeRequest {
    pub enabled: bool,
    pub cursor_area: Option<Rect>,
}

/// Cursor icon requested by a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorRequest {
    Crosshair,
    Default,
    Grab,
    Grabbing,
    EwResize,
    NsResize,
    /// Text input I-beam cursor.
    Text,
}

/// Eyedropper mode requested by a widget (for screen color sampling).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EyedropperRequest {
    pub active: bool,
    /// Position of the eyedropper button or magnifier hotspot in widget-local coords.
    pub hotspot: Option<Point>,
}

/// Platform-neutral accessibility role for a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilityRole {
    /// Static text or label.
    Label,
    /// Push button.
    Button,
    /// Binary checkbox.
    Checkbox,
    /// Numeric slider.
    Slider,
    /// Editable single-line text field.
    TextInput,
    /// Editable multiline text field.
    MultilineTextInput,
    /// Popup or dropdown menu.
    Menu,
    /// Command or submenu entry within a menu.
    MenuItem,
    /// Scrollable viewport.
    ScrollView,
    /// Draggable splitter between panes.
    Splitter,
    /// Time-based editor surface with tracks, clips, and a playhead.
    Timeline,
    /// Selectable item grid or collection browser.
    Grid,
    /// Interactive canvas or preview surface.
    Canvas,
    /// Color well or full color picker control.
    ColorPicker,
    /// Generic focusable or structural group.
    Group,
}

/// Accessibility state exposed by a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccessibilityState {
    /// Whether the control can receive focus.
    pub focusable: bool,
    /// Whether the control currently has focus.
    pub focused: bool,
    /// Whether the control is disabled.
    pub disabled: bool,
    /// Whether the control exposes readable content without authoring input.
    pub read_only: bool,
    /// Optional checked state for checkboxes and similar controls.
    pub checked: Option<bool>,
    /// Optional pressed state for push buttons.
    pub pressed: Option<bool>,
    /// Optional expanded state for popovers, dropdowns, and disclosure widgets.
    pub expanded: Option<bool>,
    /// Optional selected state for list items, tabs, and timeline objects.
    pub selected: Option<bool>,
}

/// Accessibility value exposed by a widget.
#[derive(Debug, Clone, PartialEq)]
pub enum AccessibilityValue {
    /// Editable or readable text value.
    Text(String),
    /// Floating value with an inclusive range, preserving f64 domain precision.
    /// Generic control coordinates may be promoted here; a declared domain
    /// adapter supplies its actual value and range instead.
    Number { value: f64, min: f64, max: f64 },
    /// Exact signed integer value and inclusive range, without a float roundtrip.
    Integer { value: i64, min: i64, max: i64 },
    /// Scroll position and range.
    Scroll {
        x: f32,
        y: f32,
        max_x: f32,
        max_y: f32,
    },
    /// Normalized RGBA color channels in the 0..1 range.
    Color { r: f32, g: f32, b: f32, a: f32 },
    /// Time-based editor surface state.
    Timeline {
        playhead_frame: i64,
        max_frame: i64,
        track_count: usize,
        clip_count: usize,
        selected_track_count: usize,
        selected_clip_count: usize,
    },
    /// Selectable collection state.
    Collection {
        total_count: usize,
        visible_count: usize,
        selected_count: usize,
    },
    /// Preview/canvas state.
    Viewer {
        source_width: u32,
        source_height: u32,
        /// Raster dimensions of the visible frame before any Viewer crop.
        frame_size: Option<(u32, u32)>,
        zoom_scale: Option<f32>,
    },
}

/// Text exposed by the current editing model to a native accessibility client.
/// Runs preserve real grapheme boundaries and word navigation; their ordered
/// contents concatenate to the committed text. No IME preedit enters this view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibilityTextRun {
    pub text: String,
    pub character_lengths: Vec<u8>,
    pub word_starts: Vec<u8>,
    pub continues_line: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessibilityTextPosition {
    pub run: usize,
    pub character: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibilityText {
    pub runs: Vec<AccessibilityTextRun>,
    pub anchor: AccessibilityTextPosition,
    pub focus: AccessibilityTextPosition,
}

/// Platform-neutral accessibility metadata for a widget.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessibilityNode {
    /// Widget identifier that owns this metadata.
    pub widget_id: WidgetId,
    /// Nearest semantic parent, including a control-owned virtual item parent.
    pub parent_id: Option<WidgetId>,
    /// Semantic role.
    pub role: AccessibilityRole,
    /// User-facing accessible name.
    pub name: Option<String>,
    /// Current state.
    pub state: AccessibilityState,
    /// Optional value for editable or range controls.
    pub value: Option<AccessibilityValue>,
    /// Sequential focus order assigned by [`collect_accessibility_nodes`].
    pub focus_order: Option<u32>,
}

/// Accessible action region painted and handled by a composite widget.
///
/// The key is stable within its parent widget. Native adapters use the parent's
/// normal pointer event path to activate the region; no second action owner is
/// created for controls drawn inside a single widget.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessibilityVirtualNode {
    pub key: u64,
    pub role: AccessibilityRole,
    pub name: String,
    pub bounds: Rect,
    pub enabled: bool,
}

impl AccessibilityNode {
    /// Create metadata for a widget.
    pub fn new(widget_id: WidgetId, role: AccessibilityRole) -> Self {
        Self {
            widget_id,
            parent_id: None,
            role,
            name: None,
            state: AccessibilityState::default(),
            value: None,
            focus_order: None,
        }
    }

    /// Set the accessible name.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.name = (!name.is_empty()).then_some(name);
        self
    }

    /// Set the accessibility state.
    pub fn with_state(mut self, state: AccessibilityState) -> Self {
        self.state = state;
        self
    }

    /// Set the accessibility value.
    pub fn with_value(mut self, value: AccessibilityValue) -> Self {
        self.value = Some(value);
        self
    }
}

/// Keyboard key whose matching release completes one button activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardActivationKey {
    /// Complete an Enter activation on the matching Enter release.
    Enter,
    /// Complete a Space activation on the matching Space release.
    Space,
}

/// Owned release intent for the exact enabled semantic control being inspected.
///
/// Its key is retained only within the same role, panel and live author session.
/// The replacement control executes its fresh callback on the matching release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardActivationLease {
    /// Exact activation key that must be released once.
    pub key: KeyboardActivationKey,
}

/// Exact numeric presentation baseline used only to admit a retained input draft.
///
/// Floating bits preserve declared precision and signed zero. This baseline is
/// compared with a fresh model; it never replaces that model's author value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericInputInspectionValue {
    /// IEEE 754 bits of an f32 numeric input value.
    Float32(u32),
    /// IEEE 754 bits of an f64 numeric input value.
    Float64(u64),
    /// Exact signed integer numeric input value.
    Integer(i64),
}

/// Fresh numeric model contract required before a local text draft can resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumericInputInspectionContract {
    /// Exact committed baseline, compared and never copied into author state.
    pub baseline: NumericInputInspectionValue,
    /// Inclusive lower entry bound.
    pub min: NumericInputInspectionValue,
    /// Inclusive upper entry bound.
    pub max: NumericInputInspectionValue,
    /// Configured keyboard increment, or the default increment when absent.
    pub step: Option<NumericInputInspectionValue>,
    /// Minimum display decimals, which also govern default keyboard stepping.
    pub minimum_decimals: usize,
}

/// Maximum number of retained local text edit entries.
pub const TEXT_INPUT_HISTORY_MAX_ENTRIES: usize = 100;
/// Maximum retained UTF-8 snapshot allocation per local text history (16 MiB).
pub const TEXT_INPUT_HISTORY_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Logical cluster supplying a caret's visual association at a BiDi seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextCaretAffinity {
    /// The next logical grapheme supplies the caret position.
    BeforeNext,
    /// The previous logical grapheme supplies the caret position.
    AfterPrevious,
}

/// A local single-line caret/selection endpoint, independent of layout pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextInputCaretPosition {
    /// Logical grapheme offset in the owned draft.
    pub grapheme_index: usize,
    /// Logical adjacent cluster associated with this visual position.
    pub affinity: TextCaretAffinity,
}

impl TextInputCaretPosition {
    /// Default association for a programmatically synchronized logical boundary.
    pub const fn at_logical_boundary(grapheme_index: usize) -> Self {
        Self {
            grapheme_index,
            affinity: if grapheme_index == 0 {
                TextCaretAffinity::BeforeNext
            } else {
                TextCaretAffinity::AfterPrevious
            },
        }
    }
}

impl Default for TextInputCaretPosition {
    fn default() -> Self {
        Self::at_logical_boundary(0)
    }
}

/// One bounded local text edit's reversible grapheme-based snapshots.
/// This is inspection data, independent of author history and callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputHistoryInspectionEntry {
    /// Text before the local edit.
    pub text_before: String,
    /// Text after the local edit.
    pub text_after: String,
    /// Grapheme caret before the local edit.
    pub cursor_before: TextInputCaretPosition,
    /// Grapheme caret after the local edit.
    pub cursor_after: TextInputCaretPosition,
    /// Selection anchor before the local edit.
    pub anchor_before: Option<TextInputCaretPosition>,
    /// Selection anchor after the local edit.
    pub anchor_after: Option<TextInputCaretPosition>,
}
/// Bounded local Undo/Redo snapshots admitted with the same numeric draft owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputHistoryInspectionState {
    /// Retained text edits; both entry-count and allocation budgets apply.
    pub entries: Vec<TextInputHistoryInspectionEntry>,
    /// Number of retained entries already applied to the current text.
    pub position: usize,
    /// An unconfirmed text interaction owns history keys even after exhaustion or eviction.
    pub owns_input: bool,
}

/// Local committed-text draft with grapheme-based selection and caret coordinates.
///
/// IME preedit, pointer selection/capture, author history and callbacks are excluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputDraftInspectionState {
    /// Unconfirmed single-line text.
    pub text: String,
    /// Caret grapheme offset and visual cluster association.
    pub cursor: TextInputCaretPosition,
    /// Selection anchor grapheme offset and visual cluster association, when present.
    pub selection_anchor: Option<TextInputCaretPosition>,
    /// Bounded local history and its unconfirmed keyboard ownership.
    pub history: TextInputHistoryInspectionState,
}

/// Numeric input's owned local draft, admitted only by an exact fresh contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumericInputInspectionState {
    /// Original model contract that the newly projected model must equal.
    pub contract: NumericInputInspectionContract,
    /// Local text, selection and caret; no authoritative value or callback.
    pub draft: TextInputDraftInspectionState,
}

/// Inspection identity for one explicitly addressed author control.
///
/// Hosts match the exact key, panel and live author session before restoring it.
/// It carries focus and explicitly owned keyboard input intent. Numeric drafts
/// require an exact fresh baseline/contract. Author values, callbacks, pointer
/// state/capture, menu paths and IME preedit are never restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlInspectionState {
    /// Application-owned semantic address, independent of presentation and value.
    pub key: String,
    /// Identity resolved by the sole event router in the replacement tree.
    pub widget_id: WidgetId,
    /// Compatible input role required by a replacement control.
    pub role: AccessibilityRole,
    /// Local keyboard focus presentation.
    pub focused: bool,
    /// Whether keyboard focus should be drawn.
    pub focus_visible: bool,
    /// Pending release intent; cleared at modal and invalid-owner boundaries.
    pub keyboard_activation: Option<KeyboardActivationLease>,
    /// Numeric local draft; boxed so ordinary control inspection stays compact.
    pub numeric_input: Option<Box<NumericInputInspectionState>>,
}

/// A semantic clipboard command addressed to the original editing control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditCommand {
    /// Copy and remove the selected content.
    Cut,
    /// Copy the selected content.
    Copy,
    /// Insert clipboard content into the editing control.
    Paste,
}

impl EditCommand {
    /// All commands in availability projection order.
    pub const ALL: [Self; 3] = [Self::Cut, Self::Copy, Self::Paste];

    /// Index into a command availability projection.
    pub const fn index(self) -> usize {
        match self {
            Self::Cut => 0,
            Self::Copy => 1,
            Self::Paste => 2,
        }
    }

    /// The editor action used when a control does not own this command.
    pub const fn action(self) -> &'static Action {
        match self {
            Self::Cut => &Action::Cut,
            Self::Copy => &Action::Copy,
            Self::Paste => &Action::Paste,
        }
    }
}

/// A single command issued by menu chrome after its widget event completes.
#[derive(Debug, Clone)]
pub enum MenuCommand {
    /// Resolve against the original editing control.
    Edit(EditCommand),
    /// Confirm pending editor input before dispatching the application action.
    Action(Action),
}

/// Side-effect requests emitted by widgets while handling an input event.
///
/// Widgets stay platform independent: they record intent here, and the app or
/// event router decides how to apply it to winit/the OS.
#[derive(Debug, Clone, Default)]
pub struct EventRequests {
    /// Execute against the editing control after dismissing command chrome.
    pub menu_command: Option<MenuCommand>,
    pub pointer_capture: Option<PointerCaptureRequest>,
    pub ime: Option<ImeRequest>,
    pub cursor: Option<CursorRequest>,
    pub eyedropper: Option<EyedropperRequest>,
    pub drag: Option<DragRequest>,
    pub repaint: bool,
}

impl EventRequests {
    pub fn request_pointer_capture(&mut self, widget: WidgetId) {
        self.pointer_capture = Some(PointerCaptureRequest::Capture(widget));
    }

    pub fn release_pointer_capture(&mut self, widget: WidgetId) {
        self.pointer_capture = Some(PointerCaptureRequest::Release(widget));
    }

    pub fn clear_pointer_capture(&mut self) {
        self.pointer_capture = Some(PointerCaptureRequest::Clear);
    }

    pub fn set_ime_enabled(&mut self, enabled: bool, cursor_area: Option<Rect>) {
        self.ime = Some(ImeRequest { enabled, cursor_area });
    }

    pub fn set_cursor(&mut self, cursor: CursorRequest) {
        self.cursor = Some(cursor);
    }

    pub fn set_eyedropper(&mut self, active: bool, hotspot: Option<Point>) {
        self.eyedropper = Some(EyedropperRequest { active, hotspot });
    }

    pub fn begin_drag(&mut self, payload: DragPayload) {
        self.drag = Some(DragRequest::Begin(payload));
    }

    pub fn cancel_drag(&mut self) {
        self.drag = Some(DragRequest::Cancel);
    }

    pub fn request_repaint(&mut self) {
        self.repaint = true;
    }
}

/// 事件上下文（event 方法使用，可 dispatch Action）
pub struct EventContext<'a> {
    /// 焦点管理器
    pub focus: &'a mut dyn FocusManager,
    /// 快捷键管理器
    pub shortcut: &'a mut dyn ShortcutManager,
    /// Tooltip 管理器
    pub tooltip: &'a mut dyn TooltipManager,
    /// 派发 Action（闭包，由框架注入）
    pub dispatch: &'a dyn Fn(Action),
    /// 平台服务
    pub platform: &'a dyn PlatformService,
    /// Widget-to-router/app side-effect requests for this event.
    pub requests: &'a mut EventRequests,
}

impl EventContext<'_> {
    /// Request a semantic command without changing its editing owner.
    pub fn request_edit_command(&mut self, command: EditCommand) {
        self.requests.menu_command = Some(MenuCommand::Edit(command));
    }

    /// Confirm pending editor input before dispatching a menu action.
    pub fn request_menu_action(&mut self, action: Action) {
        self.requests.menu_command = Some(MenuCommand::Action(action));
    }

    pub fn request_pointer_capture(&mut self, widget: WidgetId) {
        self.requests.request_pointer_capture(widget);
    }

    pub fn release_pointer_capture(&mut self, widget: WidgetId) {
        self.requests.release_pointer_capture(widget);
    }

    pub fn clear_pointer_capture(&mut self) {
        self.requests.clear_pointer_capture();
    }

    pub fn set_ime_enabled(&mut self, enabled: bool, cursor_area: Option<Rect>) {
        self.requests.set_ime_enabled(enabled, cursor_area);
    }

    pub fn set_cursor(&mut self, cursor: CursorRequest) {
        self.requests.set_cursor(cursor);
    }

    pub fn set_eyedropper(&mut self, active: bool, hotspot: Option<Point>) {
        self.requests.set_eyedropper(active, hotspot);
    }

    pub fn begin_drag(&mut self, payload: DragPayload) {
        self.requests.begin_drag(payload);
    }

    pub fn cancel_drag(&mut self) {
        self.requests.cancel_drag();
    }

    pub fn request_repaint(&mut self) {
        self.requests.request_repaint();
    }
}

/// 绘制上下文（paint 方法使用）
///
/// Widget::paint() 通过此上下文发出绘制命令。
/// `encoder` 字段的实际类型在 `mondrian-ui-renderer` 中定义。
/// 这里使用 trait object 打破循环依赖。
pub struct PaintContext<'a> {
    /// 绘制命令编码器 —— Widget::paint() 向它写入 DrawCommand
    pub encoder: &'a mut dyn DrawCommandEncoder,
    /// 当前主题
    pub theme: &'a Theme,
    /// 当前裁剪区域
    pub clip_rect: Rect,
    /// Native Window pixels per layout point; also used by raster producers.
    pub pixels_per_point: f32,
}

impl PaintContext<'_> {
    /// Push a renderer clip narrowed by the currently active paint clip.
    ///
    /// Widget code should use this helper instead of calling
    /// [`DrawCommandEncoder::push_clip`] directly. `TreeWalker::paint_clipped`
    /// stores the root/window clip in `PaintContext.clip_rect`; intersecting
    /// here keeps widget-local clips, root clips, and renderer scissors aligned.
    pub fn push_clip(&mut self, bounds: Rect) {
        self.encoder.push_clip(self.clip_rect.intersection(&bounds));
    }

    /// Pop the most recent clip pushed through [`Self::push_clip`].
    pub fn pop_clip(&mut self) {
        self.encoder.pop_clip();
    }
}

/// 绘制命令编码器 trait —— 打破 mondrian-ui-core ↔ mondrian-ui-renderer 循环依赖
///
/// `mondrian-ui-renderer::command::DrawEncoder` 实现此 trait。
pub trait DrawCommandEncoder {
    fn push_clip(&mut self, bounds: Rect);
    fn pop_clip(&mut self);
    fn draw_rect(&mut self, bounds: Rect, color: mondrian_core::Color, corner_radius: f32);

    /// Fill alternating squares starting at the top-left. Unpainted cells
    /// preserve the underlying surface. Encoders may draw this as one quad.
    fn draw_checker_tiles(&mut self, bounds: Rect, color: mondrian_core::Color, tile: f32) {
        if !tile.is_finite()
            || tile <= 0.0
            || !bounds.width.is_finite()
            || !bounds.height.is_finite()
        {
            return;
        }
        let columns = (bounds.width / tile).ceil() as usize;
        let rows = (bounds.height / tile).ceil() as usize;
        for row in 0..rows {
            for column in (row % 2..columns).step_by(2) {
                let x = column as f32 * tile;
                let y = row as f32 * tile;
                self.draw_rect(
                    Rect::new(
                        bounds.x + x,
                        bounds.y + y,
                        (bounds.width - x).min(tile),
                        (bounds.height - y).min(tile),
                    ),
                    color,
                    0.0,
                );
            }
        }
    }

    /// Draw a filled rectangle with per-corner radii.
    ///
    /// The default implementation falls back to [`Self::draw_rect`] with the
    /// maximum corner radius.
    fn draw_rect_radii(&mut self, bounds: Rect, color: mondrian_core::Color, radii: CornerRadii) {
        self.draw_rect(bounds, color, radii.max_radius());
    }
    /// Draw a soft rounded-rectangle shadow.
    ///
    /// Production renderers should implement this as an analytic or blurred
    /// shadow primitive. The default fallback keeps tests and simple encoders
    /// functional by drawing a conservative expanded rectangle.
    fn draw_soft_shadow(
        &mut self,
        bounds: Rect,
        color: mondrian_core::Color,
        corner_radius: f32,
        blur_radius: f32,
        spread: f32,
        offset: glam::Vec2,
    ) {
        let expansion = blur_radius.max(0.0) + spread.max(0.0);
        self.draw_rect(
            Rect::new(
                bounds.x + offset.x - expansion,
                bounds.y + offset.y - expansion,
                bounds.width + expansion * 2.0,
                bounds.height + expansion * 2.0,
            ),
            color,
            corner_radius + expansion,
        );
    }
    /// Draw a GPU-interpolated rectangle gradient.
    ///
    /// Color order is top-left, top-right, bottom-left, bottom-right.
    fn draw_gradient_rect(
        &mut self,
        bounds: Rect,
        colors: [mondrian_core::Color; 4],
        corner_radius: f32,
    ) {
        self.draw_rect(bounds, colors[0], corner_radius);
    }
    fn draw_line(&mut self, start: Point, end: Point, width: f32, color: mondrian_core::Color);
    fn draw_triangles(&mut self, _vertices: &[Point], _color: mondrian_core::Color) {}
    fn draw_colored_triangles(&mut self, _vertices: &[(Point, mondrian_core::Color)]) {}
    fn draw_colored_triangles_in_rect(
        &mut self,
        vertices: &[(Point, mondrian_core::Color)],
        _mask_bounds: Rect,
        _corner_radius: f32,
    ) {
        self.draw_colored_triangles(vertices);
    }
    /// Draw a cached RGBA raster image from the renderer-owned image atlas.
    ///
    /// The `key` must be stable for a given image payload. Production encoders
    /// upload the bytes once and then reuse the cached atlas slot.
    fn draw_raster_image(
        &mut self,
        _key: &str,
        _bounds: Rect,
        _width: u32,
        _height: u32,
        _color_space: crate::types::RasterImageColorSpace,
        _rgba: Arc<[u8]>,
        _tint: mondrian_core::Color,
    ) {
    }
    /// Draw a renderer-registered GPU texture by stable key.
    ///
    /// This is the widget-layer boundary for native preview frames: widgets
    /// never own backend GPU handles, and production renderers resolve the key
    /// through their own texture registry.
    fn draw_external_texture(
        &mut self,
        _key: &str,
        _bounds: Rect,
        _uv_rect: Rect,
        _tint: mondrian_core::Color,
    ) {
    }
    fn draw_text(
        &mut self,
        text: &str,
        font_size: f32,
        position: Point,
        color: mondrian_core::Color,
    );

    /// Draw wrapped text constrained to `max_width`.
    ///
    /// Implementations that do not support paragraph layout may fall back to
    /// single-line text; the production renderer resolves this through
    /// `mondrian-ui-text` and cosmic-text.
    fn draw_text_box(
        &mut self,
        text: &str,
        font_size: f32,
        position: Point,
        max_width: f32,
        color: mondrian_core::Color,
    ) {
        let _ = max_width;
        self.draw_text(text, font_size, position, color);
    }
    fn push_translate(&mut self, offset: glam::Vec2);
    fn pop_transform(&mut self);
}

/// How a finger movement starting on a widget competes with viewport scrolling.
/// The closest explicit policy wins, including when a panel contains nested controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchDrag {
    /// Defer to the enclosing widget. A root with no policy uses direct dragging.
    #[default]
    Inherit,
    /// Drag the control on either axis.
    Direct,
    /// Pan the enclosing list or viewport without activating the initial target.
    Scroll,
    /// Drag along the horizontal axis, scroll along the vertical axis.
    Horizontal,
    /// Scroll vertically on a swipe. A short hold permits dragging an item in any direction.
    DragSource,
    /// Drag along the vertical axis, scroll along the horizontal axis.
    Vertical,
    /// Drag with one finger. Allow scale gestures over this editing surface.
    Canvas,
}

/// 所有 UI 控件的统一接口
///
/// ## 实现要求
///
/// * `measure` 必须是纯函数（不修改自身状态）
/// * `paint` 必须是纯读操作（不产生副作用）
/// * `event` 中可以 dispatch Action
/// * `layout` 递归调用子 Widget 的 layout
pub trait Widget {
    /// 返回 Widget 的唯一标识
    fn id(&self) -> WidgetId;

    /// Whether an in-progress interaction needs this widget instance to survive
    /// model refresh until the matching release or cancellation event arrives.
    fn has_transient_interaction(&self) -> bool {
        false
    }

    /// Return the editor panel kind represented by this widget, if it is a
    /// panel boundary.
    ///
    /// Leaf widgets normally return `None`; containers such as `PanelSlot`
    /// expose this so the event router can derive focused-panel context without
    /// individual controls hardcoding panel identities.
    fn panel_kind(&self) -> Option<PanelKind> {
        None
    }

    /// 给定约束，返回期望尺寸。纯函数。
    fn measure(&self, constraint: LayoutConstraint) -> Size;

    /// Upper bound in logical points when a layout distributes extra horizontal
    /// space. This never prevents a field from shrinking in a narrow container.
    fn max_layout_width(&self) -> f32 {
        f32::INFINITY
    }

    /// Resolve gesture intent at touch-down, before a drag can change the model.
    fn touch_drag(&self, _position: Point) -> TouchDrag {
        TouchDrag::Inherit
    }

    /// 给定最终 bounds，计算自身及子 Widget 的布局。
    fn layout(&mut self, bounds: Rect);

    /// Move existing content after a scroll offset change. Parents must use
    /// normal layout for size, content or style changes. Containers may reuse
    /// measured sizes but must update all absolute paint and input bounds.
    fn layout_after_scroll(&mut self, bounds: Rect) {
        self.layout(bounds);
    }

    /// 处理输入事件。
    /// 返回 `Handled` 则停止冒泡，`Ignored` 则继续向父级传递。
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult;

    /// Whether this is command chrome that temporarily suspends editing focus.
    fn is_command_menu(&self) -> bool {
        false
    }

    /// Control-owned availability; `None` uses the application domain's fallback.
    fn edit_command_available(&self, _command: EditCommand) -> Option<bool> {
        None
    }

    /// Execute a semantic command. An owned refusal must return `Handled`.
    fn edit_command(&mut self, _command: EditCommand, _ctx: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    /// Project the editing owner's availability into command chrome.
    fn set_edit_command_availability(&mut self, availability: [Option<bool>; 3]) {
        for index in 0..self.child_count() {
            if let Some(child) = self.child_mut(index) {
                child.set_edit_command_availability(availability);
            }
        }
    }

    /// Commit pending input before a container submits its form.
    ///
    /// Returns whether a value changed. The default visits every logical child;
    /// editable leaves dispatch their confirmed values through the same context.
    fn commit_pending_input(&mut self, ctx: &mut EventContext) -> bool {
        let mut changed = false;
        for index in 0..self.child_count() {
            if let Some(child) = self.child_mut(index) {
                changed |= child.commit_pending_input(ctx);
            }
        }
        changed
    }

    /// Called on ancestors before a descendant receives an event.
    ///
    /// This is for parent-owned chrome that must win over child hit targets,
    /// such as dock splitter handles, or a numeric pair that owns domain keyboard
    /// adjustments for its exactly focused Slider. Keyboard admission stays
    /// within the Router's active modal scope. It must not re-dispatch the event
    /// to children or create another focus authority.
    fn before_child_event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    /// Called on ancestors after a descendant handled an event.
    ///
    /// This is for parent-owned state that depends on a child interaction, such
    /// as a tab container rebuilding content after its tab bar changes active
    /// index. It must not re-dispatch the event to children.
    fn after_child_event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    /// 发出绘制命令。纯读操作。encoder 通过 &mut 访问。
    fn paint(&self, ctx: &mut PaintContext);

    /// 发出顶层覆盖物绘制命令。默认递归绘制子树 overlay。
    ///
    /// Popover、dropdown、context menu、tooltip 等不应被后绘制的普通
    /// 内容压住的 UI chrome 应在这里绘制。需要外部点击关闭的顶层弹层
    /// 在打开时应让 `overlay_hit_test()` 覆盖窗口，再在 `event()` 内
    /// 区分内部/外部命中并关闭或处理事件。
    fn paint_overlay(&self, ctx: &mut PaintContext) {
        for index in 0..self.child_count() {
            if let Some(child) = self.child(index) {
                child.paint_overlay(ctx);
            }
        }
    }

    /// 判断点是否命中此 Widget 拥有的顶层覆盖物。
    ///
    /// 这个命中层和 `paint_overlay()` 对齐，优先于普通内容命中。打开的
    /// dropdown、context menu、popover、取色器弹窗等需要覆盖 sibling
    /// panel 普通内容的组件应重写此方法。默认返回 `false`。
    fn overlay_hit_test(&self, _point: Point) -> bool {
        false
    }

    /// 判断点是否命中此 Widget（用于 HitTest）
    ///
    /// 默认返回 `false`（不拦截任何点击）。
    /// 所有具体 Widget 实现 **必须** 重写此方法以使用自身的 bounds 判定。
    fn hit_test(&self, _point: Point) -> bool {
        false
    }

    /// Optional viewport that clips normal child hit testing.
    ///
    /// Scroll containers and other clipped viewports should return their
    /// visible content rect here. Overlay hit testing is intentionally not
    /// clipped by this method, so popovers owned by clipped children can still
    /// escape their parent panel when open.
    fn child_hit_test_clip(&self) -> Option<Rect> {
        None
    }

    /// 子 Widget 遍历（用于事件冒泡和焦点遍历）
    fn children(&self) -> &[Box<dyn Widget>] {
        &[]
    }

    /// 可变子 Widget 访问
    fn children_mut(&mut self) -> &mut [Box<dyn Widget>] {
        &mut []
    }

    /// Number of logical children.
    ///
    /// Containers with children stored as named fields can override this and
    /// `child()` / `child_mut()` without reshaping their storage into a Vec.
    fn child_count(&self) -> usize {
        self.children().len()
    }

    /// Immutable child access by logical z/order index.
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.children().get(index).map(|child| child.as_ref())
    }

    /// Mutable child access by logical z/order index.
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match self.children_mut().get_mut(index) {
            Some(child) => Some(child.as_mut()),
            None => None,
        }
    }

    /// 向下转型支持。默认返回 None。具体 Widget 可重写以支持类型检测。
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Mutable downcast support. Defaults to `None`.
    ///
    /// Stateful containers can override this to migrate child state when a
    /// model refresh rebuilds part of the widget tree.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// Whether this widget can receive keyboard focus (Tab/Shift+Tab traversal).
    ///
    /// Defaults to `false`. Interactive widgets (Button, Checkbox, Slider,
    /// TextInput, ColorPicker, Dropdown, CurveEditor, List) override to return
    /// `true`.
    fn can_focus(&self) -> bool {
        false
    }

    /// Set an explicit semantic key on this control, without dispatching input.
    ///
    /// Returns false for widgets that do not support semantic focus inspection.
    /// Containers do not assign keys recursively: compound builders must address
    /// their exact control roles, so siblings never share an accidental identity.
    fn set_control_inspection_key(&mut self, _key: Option<String>) -> bool {
        false
    }

    /// Whether this addressed text draft permits model refresh without capturing it.
    ///
    /// This allocation-free admission predicate introduces no focus authority.
    /// Actual restoration still requires unique semantic identity and fresh owner
    /// contracts. Unaddressed inputs and unsupported widgets return false.
    fn can_inspect_text_draft(&self) -> bool {
        false
    }

    /// Inspect focus and supported local input intent; pointer and author state stay live.
    fn control_inspection_state(&self) -> Option<ControlInspectionState> {
        None
    }

    /// Restore only the same enabled semantic control and compatible input role.
    /// New model values, schemas and callbacks remain authoritative.
    fn restore_control_inspection_state(&mut self, _state: &ControlInspectionState) -> bool {
        false
    }

    /// Cancel an owned keyboard release intent at an input-scope boundary.
    ///
    /// Returns whether an intent was canceled. Focus, widget identity, pointer
    /// capture, author values and text drafts are unaffected. Scope owners invoke
    /// this directly when opening a modal, even before the next routed event.
    fn cancel_keyboard_activation(&mut self) -> bool {
        false
    }

    /// Active modal subtree that owns keyboard input and focus traversal.
    ///
    /// The root declares this directly. The scope must name a current descendant;
    /// `None` permits ordinary root traversal. Background shortcuts are suspended
    /// while a scope is active, including when it has no focusable controls.
    fn keyboard_focus_scope(&self) -> Option<WidgetId> {
        None
    }

    /// Whether the currently focused state of this widget accepts committed
    /// text input.
    ///
    /// Text-capable widgets return `true` only while their editable field is
    /// active. The event router uses this to keep unmodified printable key
    /// presses out of shortcut resolution until the platform sends the matching
    /// `TextInput` or IME commit event.
    fn accepts_text_input(&self) -> bool {
        false
    }

    /// Whether this widget owns an unfinished pointer interaction.
    ///
    /// Model hosts must retain the widget while a drag is in progress so routed
    /// pointer capture keeps its owner. This is local input state, independent
    /// of focus, accessibility, and whether the interaction has changed a value.
    /// Return false after release, cancellation, or programmatic disable.
    fn has_active_pointer_interaction(&self) -> bool {
        false
    }

    /// Supply a fresh model-owned accessible name when this control supports it.
    ///
    /// Names do not identify author controls and are never restored by semantic
    /// inspection. Return false when the control has no name override.
    fn set_accessible_name(&mut self, _name: Option<String>) -> bool {
        false
    }

    /// Accessibility metadata for this widget.
    ///
    /// Containers that are only layout structure can return `None`; controls
    /// with user-visible semantics should return a node so platform bridges can
    /// expose roles, names, values, state, and focus order.
    fn accessibility(&self) -> Option<AccessibilityNode> {
        None
    }

    /// Exact text ranges and selection supplied by an editable text model.
    /// Controls without such a projection expose their ordinary semantic value.
    fn accessibility_text(&self) -> Option<AccessibilityText> {
        None
    }

    /// Visit semantic nodes derived from this control's existing model.
    ///
    /// The default emits the control's single node. Controls with virtual items
    /// may emit additional nodes with stable identifiers and explicit parents.
    /// These nodes do not become hit-test, Tab or pointer-capture targets;
    /// their input remains owned by the control. Inspection must not dispatch.
    fn visit_accessibility_nodes(&self, visitor: &mut dyn FnMut(AccessibilityNode)) {
        if let Some(node) = self.accessibility() {
            visitor(node);
        }
    }

    /// Bounds of the semantic node in window logical coordinates, after layout.
    /// A platform bridge converts these coordinates to physical pixels.
    fn accessibility_bounds(&self) -> Option<Rect> {
        None
    }

    /// Accessible hit regions drawn within this widget rather than stored as
    /// separate child widgets.
    fn accessibility_virtual_children(&self) -> Vec<AccessibilityVirtualNode> {
        Vec::new()
    }
}

/// Collect accessibility metadata from a widget subtree.
///
/// Focus order is assigned in the same logical child traversal order used by
/// focus traversal. Non-focusable nodes keep `focus_order = None`.
pub fn collect_accessibility_nodes(root: &dyn Widget) -> Vec<AccessibilityNode> {
    let mut nodes = Vec::new();
    let mut next_focus_order = 0;
    collect_accessibility_nodes_inner(root, None, &mut nodes, &mut next_focus_order);
    nodes
}

fn collect_accessibility_nodes_inner(
    widget: &dyn Widget,
    parent_id: Option<WidgetId>,
    nodes: &mut Vec<AccessibilityNode>,
    next_focus_order: &mut u32,
) {
    let mut child_parent = parent_id;
    widget.visit_accessibility_nodes(&mut |mut node| {
        if node.widget_id == widget.id() {
            node.parent_id = parent_id;
            child_parent = Some(node.widget_id);
        } else if node.parent_id.is_none() {
            node.parent_id = child_parent;
        }
        if node.state.focusable && node.focus_order.is_none() {
            node.focus_order = Some(*next_focus_order);
            *next_focus_order = next_focus_order.saturating_add(1);
        }
        nodes.push(node);
    });
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child(index) {
            collect_accessibility_nodes_inner(child, child_parent, nodes, next_focus_order);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;
    use mondrian_core::Color;

    // ═══════════════════════════════════════════════════════════════════════
    // Test mocks
    // ═══════════════════════════════════════════════════════════════════════

    struct MockEncoder {
        rects: Vec<(Rect, Color, f32)>,
        clips: Vec<Rect>,
        clips_pushed: usize,
        clips_popped: usize,
    }

    impl MockEncoder {
        fn new() -> Self {
            Self {
                rects: vec![],
                clips: vec![],
                clips_pushed: 0,
                clips_popped: 0,
            }
        }
    }

    impl DrawCommandEncoder for MockEncoder {
        fn push_clip(&mut self, bounds: Rect) {
            self.clips.push(bounds);
            self.clips_pushed += 1;
        }
        fn pop_clip(&mut self) {
            self.clips_popped += 1;
        }
        fn draw_rect(&mut self, bounds: Rect, color: Color, corner_radius: f32) {
            self.rects.push((bounds, color, corner_radius));
        }
        fn draw_line(&mut self, _start: Point, _end: Point, _width: f32, _color: Color) {}
        fn draw_text(&mut self, _text: &str, _font_size: f32, _position: Point, _color: Color) {}
        fn push_translate(&mut self, _offset: Vec2) {}
        fn pop_transform(&mut self) {}
    }

    fn mock_paint_ctx<'a>(encoder: &'a mut MockEncoder) -> PaintContext<'a> {
        // Use a leaked dark theme to satisfy lifetime — safe in tests
        let theme: &'static Theme =
            Box::leak(Box::new(mondrian_ui_theme::ThemePreset::Dark.build()));
        PaintContext {
            pixels_per_point: 1.0,
            encoder,
            theme,
            clip_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        }
    }

    // ═══════════════════════════════════════════════════════════════════════
    // Minimal widget for testing widget contract
    // ═══════════════════════════════════════════════════════════════════════

    /// Minimal stateless widget that just draws a rect at its bounds.
    struct TestWidget {
        id: WidgetId,
        color: Color,
        bounds: Rect,
    }

    impl TestWidget {
        fn new(color: Color) -> Self {
            Self { id: WidgetId::new(), color, bounds: Rect::ZERO }
        }
    }

    impl Widget for TestWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, _constraint: LayoutConstraint) -> Size {
            Size::new(100.0, 50.0)
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, ctx: &mut PaintContext) {
            ctx.encoder.draw_rect(self.bounds, self.color, 0.0);
        }

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    struct AccessibilityTestWidget {
        id: WidgetId,
        role: Option<AccessibilityRole>,
        focusable: bool,
        children: Vec<Box<dyn Widget>>,
    }

    impl AccessibilityTestWidget {
        fn new(role: Option<AccessibilityRole>, focusable: bool) -> Self {
            Self {
                id: WidgetId::new(),
                role,
                focusable,
                children: Vec::new(),
            }
        }

        fn with_children(children: Vec<Box<dyn Widget>>) -> Self {
            Self {
                id: WidgetId::new(),
                role: None,
                focusable: false,
                children,
            }
        }
    }

    impl Widget for AccessibilityTestWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, _constraint: LayoutConstraint) -> Size {
            Size::ZERO
        }

        fn layout(&mut self, _bounds: Rect) {}

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, _ctx: &mut PaintContext) {}

        fn child_count(&self) -> usize {
            self.children.len()
        }

        fn child(&self, index: usize) -> Option<&dyn Widget> {
            self.children.get(index).map(|child| child.as_ref())
        }

        fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
            match self.children.get_mut(index) {
                Some(child) => Some(child.as_mut()),
                None => None,
            }
        }

        fn accessibility(&self) -> Option<AccessibilityNode> {
            self.role.map(|role| {
                AccessibilityNode::new(self.id, role).with_state(AccessibilityState {
                    focusable: self.focusable,
                    ..AccessibilityState::default()
                })
            })
        }
    }

    // ═══════════════════════════════════════════════════════════════════════
    // Widget contract tests
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn widget_measure_is_pure() {
        let w = TestWidget::new(Color::from_hex(0xFF0000));
        // measure should return the same result each call
        let s1 = w.measure(LayoutConstraint::LOOSE);
        let s2 = w.measure(LayoutConstraint::LOOSE);
        assert_eq!(s1, s2);
    }

    #[test]
    fn widget_layout_updates_bounds() {
        let mut w = TestWidget::new(Color::from_hex(0xFF0000));
        let bounds = Rect::new(10.0, 20.0, 100.0, 50.0);
        w.layout(bounds);
        assert_eq!(w.bounds, bounds);
    }

    #[test]
    fn widget_paint_is_pure_read() {
        let mut w = TestWidget::new(Color::from_hex(0xFF0000));
        w.layout(Rect::new(0.0, 0.0, 100.0, 50.0));

        let mut encoder = MockEncoder::new();
        {
            let mut ctx = mock_paint_ctx(&mut encoder);
            w.paint(&mut ctx);
        }
        // paint again — should produce same result
        {
            let mut ctx = mock_paint_ctx(&mut encoder);
            w.paint(&mut ctx);
        }
        assert_eq!(encoder.rects.len(), 2);
        assert_eq!(encoder.rects[0], encoder.rects[1]);
    }

    #[test]
    fn widget_hit_test_after_layout() {
        let mut w = TestWidget::new(Color::from_hex(0xFF0000));
        w.layout(Rect::new(10.0, 10.0, 100.0, 100.0));

        assert!(w.hit_test(Point::new(60.0, 60.0)));
        assert!(!w.hit_test(Point::new(0.0, 0.0)));
    }

    #[test]
    fn widget_default_hit_test_returns_false() {
        // A widget that doesn't override hit_test should reject all clicks.
        struct NoHitTestWidget;
        impl Widget for NoHitTestWidget {
            fn id(&self) -> WidgetId {
                WidgetId::new()
            }
            fn measure(&self, _c: LayoutConstraint) -> Size {
                Size::ZERO
            }
            fn layout(&mut self, _b: Rect) {}
            fn event(&mut self, _e: &UiEvent, _c: &mut EventContext) -> EventResult {
                EventResult::Ignored
            }
            fn paint(&self, _c: &mut PaintContext) {}
        }

        let w = NoHitTestWidget;
        assert!(!w.hit_test(Point::new(0.0, 0.0)));
        assert!(!w.hit_test(Point::new(f32::MAX, f32::MAX)));
    }

    #[test]
    fn widget_default_children_is_empty() {
        let mut w = TestWidget::new(Color::from_hex(0xFF0000));
        assert!(w.children().is_empty());
        assert!(w.children_mut().is_empty());
    }

    #[test]
    fn widget_id_is_accessible() {
        let w = TestWidget::new(Color::from_hex(0xFF0000));
        assert_eq!(w.id(), w.id); // idempotent
    }

    #[test]
    fn accessibility_collection_uses_nearest_semantic_parent_through_structural_wrappers() {
        let mut group = AccessibilityTestWidget::with_children(vec![Box::new(
            AccessibilityTestWidget::with_children(vec![Box::new(AccessibilityTestWidget::new(
                Some(AccessibilityRole::Button),
                true,
            ))]),
        )]);
        group.role = Some(AccessibilityRole::Group);
        let group_id = group.id;
        let root = AccessibilityTestWidget::with_children(vec![Box::new(group)]);
        let nodes = collect_accessibility_nodes(&root);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].parent_id, None);
        assert_eq!(nodes[1].parent_id, Some(group_id));
        assert_eq!(nodes[1].focus_order, Some(0));
    }

    #[test]
    fn accessibility_collection_assigns_focus_order_in_tree_order() {
        let root = AccessibilityTestWidget::with_children(vec![
            Box::new(AccessibilityTestWidget::new(
                Some(AccessibilityRole::Label),
                false,
            )),
            Box::new(AccessibilityTestWidget::new(
                Some(AccessibilityRole::Button),
                true,
            )),
            Box::new(AccessibilityTestWidget::with_children(vec![Box::new(
                AccessibilityTestWidget::new(Some(AccessibilityRole::TextInput), true),
            )])),
        ]);

        let nodes = collect_accessibility_nodes(&root);

        assert_eq!(
            nodes.iter().map(|node| node.role).collect::<Vec<_>>(),
            vec![
                AccessibilityRole::Label,
                AccessibilityRole::Button,
                AccessibilityRole::TextInput,
            ]
        );
        assert_eq!(
            nodes.iter().map(|node| node.focus_order).collect::<Vec<_>>(),
            vec![None, Some(0), Some(1)]
        );
    }

    // ═══════════════════════════════════════════════════════════════════════
    // DrawCommandEncoder trait object safety
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn draw_command_encoder_is_object_safe() {
        let encoder: &mut dyn DrawCommandEncoder = &mut MockEncoder::new();
        encoder.draw_rect(Rect::ZERO, Color::from_hex(0xFF0000), 4.0);
        encoder.push_clip(Rect::new(0.0, 0.0, 100.0, 100.0));
        encoder.pop_clip();
    }

    #[test]
    fn paint_context_push_clip_intersects_with_current_clip_rect() {
        let mut encoder = MockEncoder::new();
        let final_clip = {
            let mut ctx = mock_paint_ctx(&mut encoder);
            ctx.clip_rect = Rect::new(10.0, 20.0, 100.0, 80.0);

            ctx.push_clip(Rect::new(50.0, 0.0, 100.0, 60.0));
            ctx.pop_clip();

            ctx.clip_rect
        };

        assert_eq!(encoder.clips, vec![Rect::new(50.0, 20.0, 60.0, 40.0)]);
        assert_eq!(encoder.clips_pushed, 1);
        assert_eq!(encoder.clips_popped, 1);
        assert_eq!(final_clip, Rect::new(10.0, 20.0, 100.0, 80.0));
    }
}
