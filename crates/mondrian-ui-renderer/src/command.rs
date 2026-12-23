//! 绘制命令 —— UI 渲染的中间表示
//!
//! [`DrawCommand`] 是平台无关的 2D 绘制原语。
//! [`DrawEncoder`] 收集这些命令，然后由 [`UiRenderer`](crate::UiRenderer) 提交到 GPU。

use glam::Vec2;
use mondrian_core::Color;
use mondrian_ui_core::types::{Point, RasterImageColorSpace, Rect};
use mondrian_ui_core::widget::DrawCommandEncoder;
use mondrian_ui_theme::typography::TextStyle;
use std::sync::Arc;

use crate::CornerRadii;

fn floor_if_finite(value: f32) -> f32 {
    if value.is_finite() {
        value.floor()
    } else {
        value
    }
}

fn ceil_if_finite(value: f32) -> f32 {
    if value.is_finite() {
        value.ceil()
    } else {
        value
    }
}

fn conservative_clip_rect(rect: Rect) -> Rect {
    let left = floor_if_finite(rect.x);
    let top = floor_if_finite(rect.y);
    let right = ceil_if_finite(rect.x + rect.width);
    let bottom = ceil_if_finite(rect.y + rect.height);
    Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
}

pub(crate) fn raster_image_payload_len(width: u32, height: u32) -> Option<usize> {
    width.checked_mul(height)?.checked_mul(4).map(|len| len as usize)
}

/// Renderer-owned key for a GPU texture registered outside the raster image atlas.
///
/// This is the UI-renderer boundary needed by GPU preview/viewer paths: widgets
/// and app models can reference a stable key without owning wgpu objects.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExternalTextureKey(String);

impl ExternalTextureKey {
    /// Create a non-empty external texture key.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        (!value.is_empty()).then_some(Self(value))
    }

    /// Borrow the string form used by renderer resource registries.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ExternalTextureKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ExternalTextureKey> for String {
    fn from(key: ExternalTextureKey) -> Self {
        key.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeMask {
    pub bounds: Rect,
    pub corner_radius: f32,
}

/// 2D 绘制命令
///
/// 每个命令描述一个 GPU 可执行的绘制操作。
/// 命令序列由 DrawEncoder 收集，由 UiRenderer 批次化后提交。
#[derive(Debug, Clone)]
pub enum DrawCommand {
    /// 填充矩形（可带圆角）。`corner_radii` in pixels; shader clamps automatically.
    Rect {
        bounds: Rect,
        color: Color,
        corner_radii: CornerRadii,
    },

    /// Alternating squares anchored to the top-left of the full canvas.
    CheckerTiles {
        bounds: Rect,
        color: Color,
        tile: f32,
    },

    /// Analytic soft shadow cast by a rounded rectangle.
    ///
    /// `bounds` describes the caster before offset/spread expansion.
    SoftShadow {
        bounds: Rect,
        color: Color,
        corner_radius: f32,
        blur_radius: f32,
        spread: f32,
        offset: Vec2,
    },

    /// GPU-interpolated rectangle gradient.
    ///
    /// Color order is top-left, top-right, bottom-left, bottom-right.
    GradientRect {
        bounds: Rect,
        colors: [Color; 4],
        corner_radius: f32,
    },

    /// 文字
    Text {
        text: String,
        style: TextStyle,
        position: Point,
        /// Maximum paragraph width in pixels. `None` keeps single-line layout.
        max_width: Option<f32>,
        color: Color,
    },

    /// 图像（从纹理图集采样）
    Image {
        bounds: Rect,
        uv_rect: Rect,
        tint: Color,
    },

    /// RGBA image data to cache in the renderer-owned image atlas.
    RasterImage {
        key: String,
        bounds: Rect,
        width: u32,
        height: u32,
        color_space: RasterImageColorSpace,
        rgba: Arc<[u8]>,
        tint: Color,
    },

    /// Resolved renderer image-atlas draw. This is produced internally from
    /// [`DrawCommand::RasterImage`] after atlas allocation.
    RasterAtlasImage {
        bounds: Rect,
        uv_rect: Rect,
        tint: Color,
    },

    /// Draw a texture registered with [`UiRenderer`](crate::UiRenderer) outside
    /// the renderer-owned raster image atlas.
    ExternalTexture {
        key: ExternalTextureKey,
        bounds: Rect,
        uv_rect: Rect,
        tint: Color,
    },

    /// 线段
    Line {
        start: Point,
        end: Point,
        width: f32,
        color: Color,
    },

    /// 填充三角形列表。每三个点构成一个独立三角形。
    Triangles { vertices: Vec<Point>, color: Color },

    /// Per-vertex colored triangle list. Every three vertices form one triangle.
    ///
    /// `mask` lets non-rectangular UI like color wheels reuse the same SDF
    /// antialiasing path as rounded rectangles and circles.
    ColoredTriangles {
        vertices: Vec<(Point, Color)>,
        mask: Option<ShapeMask>,
    },

    /// 裁剪区域（后续命令在裁剪区域内绘制）
    PushClip { bounds: Rect },

    /// 弹出最近的裁剪区域
    PopClip,

    /// 平移变换
    PushTranslate { offset: Vec2 },

    /// 弹出最近的平移变换
    PopTransform,
}

/// Structural diagnostics for a draw command stream.
///
/// The batch builder remains tolerant so a bad widget does not crash the frame in
/// release builds. These counters make those issues observable by tests, debug
/// overlays, and frame telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrawCommandDiagnostics {
    /// Total commands inspected.
    pub command_count: usize,
    /// Deepest clip stack depth reached by the command stream.
    pub max_clip_depth: u32,
    /// Deepest transform stack depth reached by the command stream.
    pub max_transform_depth: u32,
    /// `PopClip` commands without a matching preceding `PushClip`.
    pub unmatched_clip_pops: u32,
    /// `PopTransform` commands without a matching preceding `PushTranslate`.
    pub unmatched_transform_pops: u32,
    /// Clip pushes still open at the end of the stream.
    pub unclosed_clip_depth: u32,
    /// Transform pushes still open at the end of the stream.
    pub unclosed_transform_depth: u32,
    /// Text commands that reached a low-level renderer entry point unresolved.
    pub unresolved_text_commands: u32,
    /// Raster image commands that have not yet been resolved into image-atlas draws.
    pub unresolved_raster_images: u32,
    /// Clip commands with non-finite coordinates or non-positive size.
    pub invalid_clip_bounds: u32,
    /// Translate commands with non-finite offsets.
    pub invalid_translate_offsets: u32,
}

impl DrawCommandDiagnostics {
    /// Whether the stream has structural issues that can change rendering semantics.
    pub fn has_structural_errors(self) -> bool {
        self.unmatched_clip_pops > 0
            || self.unmatched_transform_pops > 0
            || self.unclosed_clip_depth > 0
            || self.unclosed_transform_depth > 0
            || self.invalid_clip_bounds > 0
            || self.invalid_translate_offsets > 0
    }

    /// Whether the stream contains commands that should have been resolved first.
    pub fn has_unresolved_commands(self) -> bool {
        self.unresolved_text_commands > 0 || self.unresolved_raster_images > 0
    }
}

/// Inspect a draw command stream without mutating it.
pub fn diagnose_draw_commands(commands: &[DrawCommand]) -> DrawCommandDiagnostics {
    let mut diagnostics = DrawCommandDiagnostics {
        command_count: commands.len(),
        ..DrawCommandDiagnostics::default()
    };
    let mut clip_depth = 0u32;
    let mut transform_depth = 0u32;

    for command in commands {
        match command {
            DrawCommand::PushClip { bounds } => {
                clip_depth = clip_depth.saturating_add(1);
                diagnostics.max_clip_depth = diagnostics.max_clip_depth.max(clip_depth);
                if !rect_is_valid_clip(*bounds) {
                    diagnostics.invalid_clip_bounds =
                        diagnostics.invalid_clip_bounds.saturating_add(1);
                }
            }
            DrawCommand::PopClip => {
                if clip_depth == 0 {
                    diagnostics.unmatched_clip_pops =
                        diagnostics.unmatched_clip_pops.saturating_add(1);
                } else {
                    clip_depth -= 1;
                }
            }
            DrawCommand::PushTranslate { offset } => {
                transform_depth = transform_depth.saturating_add(1);
                diagnostics.max_transform_depth =
                    diagnostics.max_transform_depth.max(transform_depth);
                if !offset.x.is_finite() || !offset.y.is_finite() {
                    diagnostics.invalid_translate_offsets =
                        diagnostics.invalid_translate_offsets.saturating_add(1);
                }
            }
            DrawCommand::PopTransform => {
                if transform_depth == 0 {
                    diagnostics.unmatched_transform_pops =
                        diagnostics.unmatched_transform_pops.saturating_add(1);
                } else {
                    transform_depth -= 1;
                }
            }
            DrawCommand::Text { .. } => {
                diagnostics.unresolved_text_commands =
                    diagnostics.unresolved_text_commands.saturating_add(1);
            }
            DrawCommand::RasterImage { .. } => {
                diagnostics.unresolved_raster_images =
                    diagnostics.unresolved_raster_images.saturating_add(1);
            }
            DrawCommand::Rect { .. }
            | DrawCommand::CheckerTiles { .. }
            | DrawCommand::SoftShadow { .. }
            | DrawCommand::GradientRect { .. }
            | DrawCommand::Image { .. }
            | DrawCommand::RasterAtlasImage { .. }
            | DrawCommand::ExternalTexture { .. }
            | DrawCommand::Line { .. }
            | DrawCommand::Triangles { .. }
            | DrawCommand::ColoredTriangles { .. } => {}
        }
    }

    diagnostics.unclosed_clip_depth = clip_depth;
    diagnostics.unclosed_transform_depth = transform_depth;
    diagnostics
}

/// Error returned when a command stream is not safe to retain and replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainedDrawCommandError {
    /// The command stream has unbalanced clip/transform commands or invalid stack inputs.
    Structural(DrawCommandDiagnostics),
}

/// A reusable, structurally validated draw command fragment.
///
/// This is the renderer-layer primitive for opt-in paint caching. Widgets can
/// retain expensive mostly-static paint fragments without retaining widget
/// layout, event routing, or focus state. The fragment may contain unresolved
/// text or raster image commands; the normal app frame path still resolves
/// those commands before GPU submission.
#[derive(Debug, Clone, Default)]
pub struct RetainedDrawCommands {
    commands: Vec<DrawCommand>,
    diagnostics: DrawCommandDiagnostics,
}

impl RetainedDrawCommands {
    /// Validate and retain a self-contained command stream.
    pub fn new(commands: Vec<DrawCommand>) -> Result<Self, RetainedDrawCommandError> {
        let diagnostics = diagnose_draw_commands(&commands);
        if diagnostics.has_structural_errors() {
            return Err(RetainedDrawCommandError::Structural(diagnostics));
        }

        Ok(Self { commands, diagnostics })
    }

    /// Finish an encoder and retain its balanced command stream.
    pub fn from_encoder(encoder: DrawEncoder) -> Self {
        let commands = encoder.finish();
        let diagnostics = diagnose_draw_commands(&commands);
        debug_assert!(
            !diagnostics.has_structural_errors(),
            "DrawEncoder::finish returned structurally invalid commands: {diagnostics:?}"
        );
        Self { commands, diagnostics }
    }

    /// Inspect the retained commands.
    pub fn commands(&self) -> &[DrawCommand] {
        &self.commands
    }

    /// Diagnostics captured when the command stream was retained.
    pub fn diagnostics(&self) -> DrawCommandDiagnostics {
        self.diagnostics
    }

    /// Number of commands retained in this fragment.
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    /// Whether this fragment contains no commands.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Replay the retained fragment into an active encoder.
    pub fn replay_into(&self, encoder: &mut DrawEncoder) {
        encoder.append_retained(self);
    }

    /// Consume this fragment and return the stored command stream.
    pub fn into_commands(self) -> Vec<DrawCommand> {
        self.commands
    }
}

fn rect_is_valid_clip(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

/// 绘制命令收集器
///
/// 在 Widget::paint() 中使用，将绘制命令追加到内部缓冲区。
/// 支持裁剪栈和变换栈。
#[derive(Debug, Clone, Default)]
pub struct DrawEncoder {
    commands: Vec<DrawCommand>,
    clip_depth: u32,
    transform_depth: u32,
}

impl DrawEncoder {
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
            clip_depth: 0,
            transform_depth: 0,
        }
    }

    pub fn push_clip(&mut self, bounds: Rect) {
        self.clip_depth += 1;
        self.commands
            .push(DrawCommand::PushClip { bounds: conservative_clip_rect(bounds) });
    }

    pub fn pop_clip(&mut self) {
        if self.clip_depth > 0 {
            self.clip_depth -= 1;
            self.commands.push(DrawCommand::PopClip);
        }
    }

    pub fn push_translate(&mut self, offset: Vec2) {
        self.transform_depth += 1;
        self.commands.push(DrawCommand::PushTranslate { offset });
    }

    pub fn pop_transform(&mut self) {
        if self.transform_depth > 0 {
            self.transform_depth -= 1;
            self.commands.push(DrawCommand::PopTransform);
        }
    }

    pub fn draw_rect(&mut self, bounds: Rect, color: Color, corner_radius: f32) {
        self.commands.push(DrawCommand::Rect {
            bounds,
            color,
            corner_radii: CornerRadii::all(corner_radius),
        });
    }

    /// Draw a filled rectangle with per-corner radii.
    pub fn draw_rect_radii(&mut self, bounds: Rect, color: Color, radii: CornerRadii) {
        self.commands.push(DrawCommand::Rect { bounds, color, corner_radii: radii });
    }

    pub fn draw_soft_shadow(
        &mut self,
        bounds: Rect,
        color: Color,
        corner_radius: f32,
        blur_radius: f32,
        spread: f32,
        offset: Vec2,
    ) {
        self.commands.push(DrawCommand::SoftShadow {
            bounds,
            color,
            corner_radius,
            blur_radius,
            spread,
            offset,
        });
    }

    /// Record a GPU-interpolated gradient rectangle.
    ///
    /// Color order is top-left, top-right, bottom-left, bottom-right.
    pub fn draw_gradient_rect(&mut self, bounds: Rect, colors: [Color; 4], corner_radius: f32) {
        self.commands.push(DrawCommand::GradientRect { bounds, colors, corner_radius });
    }

    pub fn draw_text(&mut self, text: &str, style: &TextStyle, position: Point, color: Color) {
        self.commands.push(DrawCommand::Text {
            text: text.to_string(),
            style: style.clone(),
            position,
            max_width: None,
            color,
        });
    }

    /// Record a wrapped text command constrained to `max_width` pixels.
    pub fn draw_text_box(
        &mut self,
        text: &str,
        style: &TextStyle,
        position: Point,
        max_width: f32,
        color: Color,
    ) {
        self.commands.push(DrawCommand::Text {
            text: text.to_string(),
            style: style.clone(),
            position,
            max_width: Some(max_width.max(1.0)),
            color,
        });
    }

    pub fn draw_image(&mut self, bounds: Rect, uv_rect: Rect, tint: Color) {
        self.commands.push(DrawCommand::Image { bounds, uv_rect, tint });
    }

    /// Record a draw using a GPU texture registered with the renderer.
    pub fn draw_external_texture(
        &mut self,
        key: ExternalTextureKey,
        bounds: Rect,
        uv_rect: Rect,
        tint: Color,
    ) {
        self.commands.push(DrawCommand::ExternalTexture { key, bounds, uv_rect, tint });
    }

    /// Record an RGBA image that the renderer should upload to its image atlas.
    pub fn draw_raster_image(
        &mut self,
        key: &str,
        bounds: Rect,
        width: u32,
        height: u32,
        color_space: RasterImageColorSpace,
        rgba: Arc<[u8]>,
        tint: Color,
    ) {
        let Some(expected_len) = raster_image_payload_len(width, height) else {
            return;
        };
        if width == 0 || height == 0 || rgba.len() != expected_len {
            return;
        }

        self.commands.push(DrawCommand::RasterImage {
            key: key.to_string(),
            bounds,
            width,
            height,
            color_space,
            rgba,
            tint,
        });
    }

    pub fn draw_line(&mut self, start: Point, end: Point, width: f32, color: Color) {
        self.commands.push(DrawCommand::Line { start, end, width, color });
    }

    pub fn draw_triangles(&mut self, vertices: &[Point], color: Color) {
        let triangle_vertex_count = vertices.len() - vertices.len() % 3;
        if triangle_vertex_count == 0 {
            return;
        }

        let vertices = vertices.iter().take(triangle_vertex_count).copied().collect();
        self.commands.push(DrawCommand::Triangles { vertices, color });
    }

    pub fn draw_colored_triangles(&mut self, vertices: &[(Point, Color)]) {
        let triangle_vertex_count = vertices.len() - vertices.len() % 3;
        if triangle_vertex_count == 0 {
            return;
        }

        let vertices = vertices.iter().take(triangle_vertex_count).copied().collect();
        self.commands.push(DrawCommand::ColoredTriangles { vertices, mask: None });
    }

    pub fn draw_colored_triangles_in_rect(
        &mut self,
        vertices: &[(Point, Color)],
        mask_bounds: Rect,
        corner_radius: f32,
    ) {
        let triangle_vertex_count = vertices.len() - vertices.len() % 3;
        if triangle_vertex_count == 0 {
            return;
        }

        let vertices = vertices.iter().take(triangle_vertex_count).copied().collect();
        self.commands.push(DrawCommand::ColoredTriangles {
            vertices,
            mask: Some(ShapeMask { bounds: mask_bounds, corner_radius }),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    /// Append a structurally validated retained command fragment.
    pub fn append_retained(&mut self, retained: &RetainedDrawCommands) {
        self.commands.extend_from_slice(retained.commands());
    }

    /// 消耗编码器，返回收集到的命令列表
    pub fn finish(self) -> Vec<DrawCommand> {
        assert_eq!(self.clip_depth, 0, "DrawEncoder: unbalanced clip push/pop");
        assert_eq!(
            self.transform_depth, 0,
            "DrawEncoder: unbalanced transform push/pop"
        );
        self.commands
    }

    /// Resolve logical UI points into backing pixels at the Window boundary.
    /// Layout and hit testing stay in points; the renderer and its surface stay
    /// in physical pixels. The entire stream is scaled together so geometry,
    /// text, clipping, shadows, and external Viewer textures share one space.
    pub fn finish_scaled(self, pixels_per_point: f32) -> Vec<DrawCommand> {
        assert!(pixels_per_point.is_finite() && pixels_per_point > 0.0);
        let mut commands = self.finish();
        if pixels_per_point == 1.0 {
            return commands;
        }
        let scale = pixels_per_point;
        let point = |p: &mut Point| {
            p.x *= scale;
            p.y *= scale;
        };
        let rect = |r: &mut Rect| {
            r.x *= scale;
            r.y *= scale;
            r.width *= scale;
            r.height *= scale;
        };
        for command in &mut commands {
            match command {
                DrawCommand::Rect { bounds, corner_radii, .. } => {
                    rect(bounds);
                    corner_radii.top_left *= scale;
                    corner_radii.top_right *= scale;
                    corner_radii.bottom_right *= scale;
                    corner_radii.bottom_left *= scale;
                }
                DrawCommand::CheckerTiles { bounds, tile, .. } => {
                    rect(bounds);
                    *tile *= scale;
                }
                DrawCommand::SoftShadow {
                    bounds,
                    corner_radius,
                    blur_radius,
                    spread,
                    offset,
                    ..
                } => {
                    rect(bounds);
                    *corner_radius *= scale;
                    *blur_radius *= scale;
                    *spread *= scale;
                    *offset *= scale;
                }
                DrawCommand::GradientRect { bounds, corner_radius, .. } => {
                    rect(bounds);
                    *corner_radius *= scale;
                }
                DrawCommand::Text { style, position, max_width, .. } => {
                    point(position);
                    style.font_size *= scale;
                    style.line_height *= scale;
                    style.letter_spacing *= scale;
                    if let Some(width) = max_width {
                        *width *= scale;
                    }
                }
                DrawCommand::Image { bounds, .. }
                | DrawCommand::RasterImage { bounds, .. }
                | DrawCommand::RasterAtlasImage { bounds, .. }
                | DrawCommand::ExternalTexture { bounds, .. } => rect(bounds),
                DrawCommand::Line { start, end, width, .. } => {
                    point(start);
                    point(end);
                    *width *= scale;
                }
                DrawCommand::Triangles { vertices, .. } => {
                    for vertex in vertices {
                        point(vertex);
                    }
                }
                DrawCommand::ColoredTriangles { vertices, mask } => {
                    for (vertex, _) in vertices {
                        point(vertex);
                    }
                    if let Some(mask) = mask {
                        rect(&mut mask.bounds);
                        mask.corner_radius *= scale;
                    }
                }
                DrawCommand::PushClip { bounds } => rect(bounds),
                DrawCommand::PushTranslate { offset } => *offset *= scale,
                DrawCommand::PopClip | DrawCommand::PopTransform => {}
            }
        }
        commands
    }
}

// ═══════════════════════════════════════════════════════════════════════════════════
// DrawCommandEncoder trait impl — bridges the circular dep between ui-core and ui-renderer
// ═══════════════════════════════════════════════════════════════════════════════════

impl DrawCommandEncoder for DrawEncoder {
    fn push_clip(&mut self, bounds: Rect) {
        self.push_clip(bounds);
    }

    fn pop_clip(&mut self) {
        self.pop_clip();
    }

    fn draw_rect(&mut self, bounds: Rect, color: Color, corner_radius: f32) {
        self.draw_rect(bounds, color, corner_radius);
    }

    fn draw_checker_tiles(&mut self, bounds: Rect, color: Color, tile: f32) {
        self.commands.push(DrawCommand::CheckerTiles { bounds, color, tile });
    }

    fn draw_rect_radii(&mut self, bounds: Rect, color: Color, radii: CornerRadii) {
        self.draw_rect_radii(bounds, color, radii);
    }

    fn draw_soft_shadow(
        &mut self,
        bounds: Rect,
        color: Color,
        corner_radius: f32,
        blur_radius: f32,
        spread: f32,
        offset: Vec2,
    ) {
        self.draw_soft_shadow(bounds, color, corner_radius, blur_radius, spread, offset);
    }

    fn draw_gradient_rect(&mut self, bounds: Rect, colors: [Color; 4], corner_radius: f32) {
        self.draw_gradient_rect(bounds, colors, corner_radius);
    }

    fn draw_line(&mut self, start: Point, end: Point, width: f32, color: Color) {
        self.draw_line(start, end, width, color);
    }

    fn draw_triangles(&mut self, vertices: &[Point], color: Color) {
        self.draw_triangles(vertices, color);
    }

    fn draw_colored_triangles(&mut self, vertices: &[(Point, Color)]) {
        self.draw_colored_triangles(vertices);
    }

    fn draw_colored_triangles_in_rect(
        &mut self,
        vertices: &[(Point, Color)],
        mask_bounds: Rect,
        corner_radius: f32,
    ) {
        self.draw_colored_triangles_in_rect(vertices, mask_bounds, corner_radius);
    }

    fn draw_raster_image(
        &mut self,
        key: &str,
        bounds: Rect,
        width: u32,
        height: u32,
        color_space: RasterImageColorSpace,
        rgba: Arc<[u8]>,
        tint: Color,
    ) {
        DrawEncoder::draw_raster_image(self, key, bounds, width, height, color_space, rgba, tint);
    }

    fn draw_external_texture(&mut self, key: &str, bounds: Rect, uv_rect: Rect, tint: Color) {
        if let Some(key) = ExternalTextureKey::new(key) {
            DrawEncoder::draw_external_texture(self, key, bounds, uv_rect, tint);
        }
    }

    fn draw_text(&mut self, text: &str, font_size: f32, position: Point, color: Color) {
        use mondrian_ui_theme::typography::FontWeight;
        let style = TextStyle {
            font_size,
            line_height: font_size * 1.3,
            font_weight: FontWeight::Regular,
            letter_spacing: 0.0,
        };
        self.draw_text(text, &style, position, color);
    }

    fn draw_text_box(
        &mut self,
        text: &str,
        font_size: f32,
        position: Point,
        max_width: f32,
        color: Color,
    ) {
        use mondrian_ui_theme::typography::FontWeight;
        let style = TextStyle {
            font_size,
            line_height: font_size * 1.3,
            font_weight: FontWeight::Regular,
            letter_spacing: 0.0,
        };
        self.draw_text_box(text, &style, position, max_width, color);
    }

    fn push_translate(&mut self, offset: Vec2) {
        self.push_translate(offset);
    }

    fn pop_transform(&mut self) {
        self.pop_transform();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ═══════════════════════════════════════════════════════════════════════
    // Helpers
    // ═══════════════════════════════════════════════════════════════════════

    fn rect() -> Rect {
        Rect::new(0.0, 0.0, 100.0, 50.0)
    }

    fn color() -> Color {
        Color::WHITE
    }

    // ═══════════════════════════════════════════════════════════════════════
    // DrawEncoder collection
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn encoder_new_is_empty() {
        let enc = DrawEncoder::new();
        assert!(enc.is_empty());
        assert_eq!(enc.command_count(), 0);
    }

    #[test]
    fn backing_scale_maps_text_clip_geometry_and_viewer_texture_together() {
        let mut encoder = DrawEncoder::new();
        encoder.push_clip(Rect::new(1.0, 2.0, 100.0, 50.0));
        encoder.draw_rect(Rect::new(2.0, 3.0, 20.0, 10.0), color(), 4.0);
        encoder.draw_text_box(
            "Viewer",
            &TextStyle {
                font_size: 14.0,
                line_height: 20.0,
                font_weight: mondrian_ui_theme::typography::FontWeight::Regular,
                letter_spacing: 0.5,
            },
            Point::new(3.0, 4.0),
            80.0,
            color(),
        );
        encoder.draw_external_texture(
            ExternalTextureKey::new("viewer").unwrap(),
            Rect::new(5.0, 6.0, 40.0, 30.0),
            Rect::new(0.0, 0.0, 1.0, 1.0),
            color(),
        );
        encoder.pop_clip();
        let commands = encoder.finish_scaled(2.0);
        assert!(matches!(
            commands[0],
            DrawCommand::PushClip { bounds }
                if bounds == Rect::new(2.0, 4.0, 200.0, 100.0)
        ));
        assert!(matches!(
            commands[1],
            DrawCommand::Rect { bounds, corner_radii, .. }
                if bounds == Rect::new(4.0, 6.0, 40.0, 20.0)
                    && corner_radii.top_left == 8.0
        ));
        assert!(matches!(
            &commands[2],
            DrawCommand::Text { style, position, max_width, .. }
                if *position == Point::new(6.0, 8.0)
                    && style.font_size == 28.0
                    && style.line_height == 40.0
                    && style.letter_spacing == 1.0
                    && *max_width == Some(160.0)
        ));
        assert!(matches!(
            commands[3],
            DrawCommand::ExternalTexture { bounds, uv_rect, .. }
                if bounds == Rect::new(10.0, 12.0, 80.0, 60.0)
                    && uv_rect == Rect::new(0.0, 0.0, 1.0, 1.0)
        ));
        assert!(matches!(commands[4], DrawCommand::PopClip));
    }

    #[test]
    fn encoder_draw_rect_adds_command() {
        let mut enc = DrawEncoder::new();
        enc.draw_rect(rect(), color(), 4.0);
        assert_eq!(enc.command_count(), 1);
        assert!(!enc.is_empty());
    }

    #[test]
    fn retained_draw_commands_replay_balanced_stream() {
        let mut retained_encoder = DrawEncoder::new();
        retained_encoder.push_clip(Rect::new(0.25, 0.25, 10.5, 8.5));
        retained_encoder.draw_rect(rect(), color(), 4.0);
        retained_encoder.pop_clip();
        let retained = RetainedDrawCommands::from_encoder(retained_encoder);

        let mut encoder = DrawEncoder::new();
        encoder.draw_line(Point::ZERO, Point::new(4.0, 4.0), 1.0, Color::WHITE);
        retained.replay_into(&mut encoder);
        encoder.draw_rect(Rect::new(4.0, 4.0, 4.0, 4.0), Color::BLACK, 0.0);

        let commands = encoder.finish();
        assert_eq!(retained.command_count(), 3);
        assert_eq!(commands.len(), 5);
        assert_eq!(diagnose_draw_commands(&commands).unclosed_clip_depth, 0);
        assert_eq!(diagnose_draw_commands(&commands).unmatched_clip_pops, 0);
    }

    #[test]
    fn retained_draw_commands_reject_structurally_invalid_streams() {
        let err = RetainedDrawCommands::new(vec![DrawCommand::PopClip])
            .expect_err("unmatched pop must not be retained");

        assert_eq!(
            err,
            RetainedDrawCommandError::Structural(DrawCommandDiagnostics {
                command_count: 1,
                unmatched_clip_pops: 1,
                ..DrawCommandDiagnostics::default()
            })
        );
    }

    #[test]
    fn retained_draw_commands_keep_unresolved_commands_observable() {
        let mut encoder = DrawEncoder::new();
        let style = mondrian_ui_theme::typography::TypographyTokens::default().body;
        encoder.draw_text("cached", &style, Point::ZERO, Color::WHITE);

        let retained = RetainedDrawCommands::from_encoder(encoder);

        assert_eq!(retained.command_count(), 1);
        assert_eq!(retained.diagnostics().unresolved_text_commands, 1);
        assert!(!retained.diagnostics().has_structural_errors());
    }

    #[test]
    fn encoder_draw_gradient_rect_records_corner_colors() {
        let mut enc = DrawEncoder::new();
        enc.draw_gradient_rect(
            rect(),
            [Color::WHITE, Color::BLACK, Color::TRANSPARENT, color()],
            4.0,
        );

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::GradientRect { colors, corner_radius, .. } => {
                assert_eq!(*corner_radius, 4.0);
                assert_eq!(colors[0], Color::WHITE);
                assert_eq!(colors[1], Color::BLACK);
                assert_eq!(colors[2], Color::TRANSPARENT);
            }
            other => panic!("expected gradient rect command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_draw_soft_shadow_adds_command() {
        let mut enc = DrawEncoder::new();
        enc.draw_soft_shadow(rect(), color(), 8.0, 24.0, 2.0, Vec2::new(0.0, 6.0));

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::SoftShadow {
                bounds, corner_radius, blur_radius, spread, offset, ..
            } => {
                assert_eq!(*bounds, rect());
                assert_eq!(*corner_radius, 8.0);
                assert_eq!(*blur_radius, 24.0);
                assert_eq!(*spread, 2.0);
                assert_eq!(*offset, Vec2::new(0.0, 6.0));
            }
            other => panic!("expected soft shadow command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_multiple_draws() {
        let mut enc = DrawEncoder::new();
        enc.draw_rect(rect(), color(), 0.0);
        enc.draw_rect(rect(), Color::BLACK, 0.0);
        enc.draw_rect(rect(), Color::TRANSPARENT, 8.0);
        assert_eq!(enc.command_count(), 3);
    }

    #[test]
    fn encoder_draw_line() {
        let mut enc = DrawEncoder::new();
        enc.draw_line(Point::new(0.0, 0.0), Point::new(100.0, 100.0), 2.0, color());
        assert_eq!(enc.command_count(), 1);
    }

    #[test]
    fn encoder_draw_triangles_preserves_subpixel_vertices_and_drops_incomplete_tail() {
        let mut enc = DrawEncoder::new();
        enc.draw_triangles(
            &[
                Point::new(0.2, 0.8),
                Point::new(10.1, 0.1),
                Point::new(0.4, 10.7),
                Point::new(99.0, 99.0),
            ],
            color(),
        );

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::Triangles { vertices, .. } => {
                assert_eq!(vertices.len(), 3);
                assert_eq!(vertices[0], Point::new(0.2, 0.8));
                assert_eq!(vertices[1], Point::new(10.1, 0.1));
                assert_eq!(vertices[2], Point::new(0.4, 10.7));
            }
            other => panic!("expected triangles command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_draw_colored_triangles_preserves_subpixel_vertices_and_drops_incomplete_tail() {
        let mut enc = DrawEncoder::new();
        enc.draw_colored_triangles(&[
            (Point::new(0.2, 0.8), Color::WHITE),
            (Point::new(10.1, 0.1), Color::BLACK),
            (Point::new(0.4, 10.7), Color::TRANSPARENT),
            (Point::new(99.0, 99.0), color()),
        ]);

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::ColoredTriangles { vertices, mask } => {
                assert!(mask.is_none());
                assert_eq!(vertices.len(), 3);
                assert_eq!(vertices[0].0, Point::new(0.2, 0.8));
                assert_eq!(vertices[1].0, Point::new(10.1, 0.1));
                assert_eq!(vertices[1].1, Color::BLACK);
            }
            other => panic!("expected colored triangles command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_draw_masked_colored_triangles_preserves_vertices_and_mask() {
        let mut enc = DrawEncoder::new();
        enc.draw_colored_triangles_in_rect(
            &[
                (Point::new(0.2, 0.8), Color::WHITE),
                (Point::new(10.1, 0.1), Color::BLACK),
                (Point::new(0.4, 10.7), Color::TRANSPARENT),
            ],
            Rect::new(1.4, 2.6, 24.2, 25.7),
            6.0,
        );

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::ColoredTriangles { vertices, mask } => {
                assert_eq!(vertices[0].0, Point::new(0.2, 0.8));
                assert_eq!(vertices[1].0, Point::new(10.1, 0.1));
                assert_eq!(
                    *mask,
                    Some(ShapeMask {
                        bounds: Rect::new(1.4, 2.6, 24.2, 25.7),
                        corner_radius: 6.0,
                    })
                );
            }
            other => panic!("expected colored triangles command, got {other:?}"),
        }
    }

    #[test]
    fn command_diagnostics_reports_balanced_stream() {
        let commands = vec![
            DrawCommand::PushClip { bounds: rect() },
            DrawCommand::PushTranslate { offset: Vec2::new(2.0, 3.0) },
            DrawCommand::Rect {
                bounds: rect(),
                color: color(),
                corner_radii: CornerRadii::all(0.0),
            },
            DrawCommand::PopTransform,
            DrawCommand::PopClip,
        ];

        let diagnostics = diagnose_draw_commands(&commands);

        assert_eq!(diagnostics.command_count, commands.len());
        assert_eq!(diagnostics.max_clip_depth, 1);
        assert_eq!(diagnostics.max_transform_depth, 1);
        assert!(!diagnostics.has_structural_errors());
        assert!(!diagnostics.has_unresolved_commands());
    }

    #[test]
    fn command_diagnostics_reports_stack_mismatches() {
        let commands = vec![
            DrawCommand::PopClip,
            DrawCommand::PopTransform,
            DrawCommand::PushClip { bounds: rect() },
            DrawCommand::PushTranslate { offset: Vec2::ZERO },
        ];

        let diagnostics = diagnose_draw_commands(&commands);

        assert_eq!(diagnostics.unmatched_clip_pops, 1);
        assert_eq!(diagnostics.unmatched_transform_pops, 1);
        assert_eq!(diagnostics.unclosed_clip_depth, 1);
        assert_eq!(diagnostics.unclosed_transform_depth, 1);
        assert!(diagnostics.has_structural_errors());
    }

    #[test]
    fn command_diagnostics_reports_unresolved_commands() {
        let style = TextStyle {
            font_size: 14.0,
            line_height: 20.0,
            font_weight: mondrian_ui_theme::typography::FontWeight::Regular,
            letter_spacing: 0.0,
        };
        let commands = vec![
            DrawCommand::Text {
                text: "hello".to_string(),
                style,
                position: Point::ZERO,
                max_width: None,
                color: color(),
            },
            DrawCommand::RasterImage {
                key: "thumb".to_string(),
                bounds: rect(),
                width: 1,
                height: 1,
                color_space: RasterImageColorSpace::Srgb,
                rgba: Arc::from(vec![255u8; 4]),
                tint: color(),
            },
        ];

        let diagnostics = diagnose_draw_commands(&commands);

        assert_eq!(diagnostics.unresolved_text_commands, 1);
        assert_eq!(diagnostics.unresolved_raster_images, 1);
        assert!(diagnostics.has_unresolved_commands());
    }

    #[test]
    fn command_diagnostics_reports_invalid_clip_and_translate() {
        let commands = vec![
            DrawCommand::PushClip { bounds: Rect::new(f32::NAN, 0.0, 10.0, 10.0) },
            DrawCommand::PushClip { bounds: Rect::new(0.0, 0.0, 0.0, 10.0) },
            DrawCommand::PushTranslate { offset: Vec2::new(f32::INFINITY, 0.0) },
            DrawCommand::PopTransform,
            DrawCommand::PopClip,
            DrawCommand::PopClip,
        ];

        let diagnostics = diagnose_draw_commands(&commands);

        assert_eq!(diagnostics.invalid_clip_bounds, 2);
        assert_eq!(diagnostics.invalid_translate_offsets, 1);
        assert!(diagnostics.has_structural_errors());
    }

    #[test]
    fn encoder_draw_text() {
        let mut enc = DrawEncoder::new();
        let style = TextStyle {
            font_size: 14.0,
            line_height: 20.0,
            font_weight: mondrian_ui_theme::typography::FontWeight::Regular,
            letter_spacing: 0.0,
        };
        enc.draw_text("hello", &style, Point::ZERO, color());
        assert_eq!(enc.command_count(), 1);
    }

    #[test]
    fn encoder_draw_text_box_records_max_width() {
        let mut enc = DrawEncoder::new();
        let style = TextStyle {
            font_size: 14.0,
            line_height: 20.0,
            font_weight: mondrian_ui_theme::typography::FontWeight::Regular,
            letter_spacing: 0.0,
        };
        enc.draw_text_box("hello world", &style, Point::ZERO, 120.0, color());

        let commands = enc.finish();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::Text { max_width, .. } => assert_eq!(*max_width, Some(120.0)),
            other => panic!("expected text command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_draw_image() {
        let mut enc = DrawEncoder::new();
        enc.draw_image(rect(), rect(), color());
        assert_eq!(enc.command_count(), 1);
    }

    #[test]
    fn encoder_draw_external_texture_records_key_without_marking_unresolved() {
        let mut enc = DrawEncoder::new();
        let key = ExternalTextureKey::new("viewer.preview.gpu").expect("non-empty key");
        enc.draw_external_texture(key.clone(), rect(), Rect::new(0.0, 0.0, 1.0, 1.0), color());

        let commands = enc.finish();

        assert_eq!(commands.len(), 1);
        assert_eq!(
            diagnose_draw_commands(&commands).unresolved_raster_images,
            0
        );
        match &commands[0] {
            DrawCommand::ExternalTexture { key: stored, uv_rect, .. } => {
                assert_eq!(stored, &key);
                assert_eq!(*uv_rect, Rect::new(0.0, 0.0, 1.0, 1.0));
            }
            other => panic!("expected external texture command, got {other:?}"),
        }
    }

    #[test]
    fn external_texture_key_rejects_empty_values() {
        assert_eq!(ExternalTextureKey::new(""), None);
    }

    #[test]
    fn encoder_draw_raster_image_records_valid_rgba_payload() {
        let mut enc = DrawEncoder::new();
        enc.draw_raster_image(
            "icon.copy.16",
            rect(),
            2,
            1,
            RasterImageColorSpace::Srgb,
            Arc::from(vec![255u8; 8]),
            color(),
        );

        let commands = enc.finish();

        assert_eq!(commands.len(), 1);
        match &commands[0] {
            DrawCommand::RasterImage { key, width, height, color_space, rgba, .. } => {
                assert_eq!(key, "icon.copy.16");
                assert_eq!((*width, *height), (2, 1));
                assert_eq!(*color_space, RasterImageColorSpace::Srgb);
                assert_eq!(rgba.len(), 8);
            }
            other => panic!("expected raster image command, got {other:?}"),
        }
    }

    #[test]
    fn encoder_draw_raster_image_rejects_mismatched_payload_size() {
        let mut enc = DrawEncoder::new();
        enc.draw_raster_image(
            "bad",
            rect(),
            2,
            2,
            RasterImageColorSpace::Srgb,
            Arc::from(vec![255u8; 8]),
            color(),
        );

        assert!(enc.is_empty());
    }

    #[test]
    fn encoder_draw_raster_image_rejects_overflowing_dimensions() {
        let mut enc = DrawEncoder::new();
        enc.draw_raster_image(
            "huge",
            rect(),
            u32::MAX,
            u32::MAX,
            RasterImageColorSpace::Srgb,
            Arc::from(vec![255u8; 4]),
            color(),
        );

        assert!(enc.is_empty());
    }

    #[test]
    fn encoder_preserves_subpixel_geometry_but_expands_clips_conservatively() {
        let mut enc = DrawEncoder::new();
        enc.push_clip(Rect::new(0.4, 1.6, 100.3, 49.8));
        enc.push_translate(Vec2::new(2.2, 3.8));
        enc.draw_rect(Rect::new(9.5, 10.4, 20.6, 30.2), color(), 4.0);
        enc.draw_line(Point::new(1.2, 2.8), Point::new(9.7, 10.1), 1.0, color());
        enc.draw_image(
            Rect::new(4.4, 5.5, 12.6, 16.1),
            Rect::new(0.25, 0.25, 0.5, 0.5),
            color(),
        );
        enc.pop_transform();
        enc.pop_clip();

        let cmds = enc.finish();
        assert!(matches!(
            cmds[0],
            DrawCommand::PushClip { bounds }
                if bounds == Rect::new(0.0, 1.0, 101.0, 51.0)
        ));
        assert!(matches!(
            cmds[1],
            DrawCommand::PushTranslate { offset }
                if offset == Vec2::new(2.2, 3.8)
        ));
        assert!(matches!(
            cmds[2],
            DrawCommand::Rect { bounds, .. }
                if bounds == Rect::new(9.5, 10.4, 20.6, 30.2)
        ));
        assert!(matches!(
            cmds[3],
            DrawCommand::Line { start, end, .. }
                if start == Point::new(1.2, 2.8) && end == Point::new(9.7, 10.1)
        ));
        assert!(matches!(
            cmds[4],
            DrawCommand::Image { bounds, uv_rect, .. }
                if bounds == Rect::new(4.4, 5.5, 12.6, 16.1)
                    && uv_rect == Rect::new(0.25, 0.25, 0.5, 0.5)
        ));
    }

    // ═══════════════════════════════════════════════════════════════════════
    // Clip push/pop
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn encoder_clip_push_pop_balanced() {
        let mut enc = DrawEncoder::new();
        enc.push_clip(rect());
        enc.draw_rect(rect(), color(), 0.0);
        enc.pop_clip();
        let cmds = enc.finish();
        assert_eq!(cmds.len(), 3); // PushClip, Rect, PopClip
    }

    #[test]
    fn encoder_nested_clips() {
        let mut enc = DrawEncoder::new();
        enc.push_clip(rect());
        enc.draw_rect(rect(), color(), 0.0);
        enc.push_clip(rect());
        enc.draw_rect(rect(), color(), 0.0);
        enc.pop_clip();
        enc.pop_clip();
        let cmds = enc.finish();
        assert_eq!(cmds.len(), 6);
    }

    #[test]
    #[should_panic(expected = "unbalanced clip push/pop")]
    fn encoder_finish_panics_on_unbalanced_clip() {
        let mut enc = DrawEncoder::new();
        enc.push_clip(rect());
        // No matching pop
        enc.finish();
    }

    #[test]
    fn encoder_extra_pop_clip_is_silently_ignored() {
        let mut enc = DrawEncoder::new();
        enc.pop_clip(); // unbalanced pop — silently ignored
        let cmds = enc.finish();
        assert!(cmds.is_empty());
    }

    // ═══════════════════════════════════════════════════════════════════════
    // Transform push/pop
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn encoder_transform_push_pop_balanced() {
        let mut enc = DrawEncoder::new();
        enc.push_translate(Vec2::new(10.0, 20.0));
        enc.draw_rect(rect(), color(), 0.0);
        enc.pop_transform();
        let cmds = enc.finish();
        assert_eq!(cmds.len(), 3);
    }

    #[test]
    #[should_panic(expected = "unbalanced transform push/pop")]
    fn encoder_finish_panics_on_unbalanced_transform() {
        let mut enc = DrawEncoder::new();
        enc.push_translate(Vec2::new(1.0, 0.0));
        enc.finish();
    }

    #[test]
    fn encoder_default_is_empty() {
        let enc = DrawEncoder::default();
        assert!(enc.is_empty());
    }

    // ═══════════════════════════════════════════════════════════════════════
    // DrawCommandEncoder trait impl
    // ═══════════════════════════════════════════════════════════════════════

    #[test]
    fn draw_encoder_implements_trait() {
        let mut enc = DrawEncoder::new();
        // Use the trait methods
        <DrawEncoder as DrawCommandEncoder>::draw_rect(&mut enc, rect(), color(), 4.0);
        <DrawEncoder as DrawCommandEncoder>::push_clip(&mut enc, rect());
        <DrawEncoder as DrawCommandEncoder>::pop_clip(&mut enc);
        <DrawEncoder as DrawCommandEncoder>::draw_line(
            &mut enc,
            Point::ZERO,
            Point::new(10.0, 10.0),
            1.0,
            color(),
        );
        <DrawEncoder as DrawCommandEncoder>::draw_external_texture(
            &mut enc,
            "viewer.preview.gpu",
            rect(),
            Rect::new(0.0, 0.0, 1.0, 1.0),
            color(),
        );
        <DrawEncoder as DrawCommandEncoder>::push_translate(&mut enc, Vec2::ZERO);
        <DrawEncoder as DrawCommandEncoder>::pop_transform(&mut enc);
        let cmds = enc.finish();
        assert_eq!(cmds.len(), 7);
        assert!(cmds.iter().any(|cmd| matches!(
            cmd,
            DrawCommand::ExternalTexture { key, .. } if key.as_str() == "viewer.preview.gpu"
        )));
    }

    #[test]
    fn draw_encoder_as_trait_object() {
        let mut enc = DrawEncoder::new();
        let dyn_enc: &mut dyn DrawCommandEncoder = &mut enc;
        dyn_enc.draw_rect(rect(), color(), 0.0);
        assert_eq!(enc.command_count(), 1);
    }
}
