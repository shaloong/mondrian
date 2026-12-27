//! Paint the exact native overlay of the currently visible Viewer frame.

use super::host::OpenFxViewerCanonicalProjection;
use crate::openfx_host::OverlayCommand;
use mondrian_core::Color;
use mondrian_ui_core::types::{Point, Rect};
use mondrian_ui_core::{DrawCommandEncoder, PaintContext};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn palette(theme: &mondrian_ui_theme::Theme) -> [[f32; 4]; 7] {
    let colors = &theme.colors;
    [
        colors.color_handle_shadow,
        colors.color_handle_outer,
        colors.primary,
        colors.text_secondary,
        colors.color_handle_outer,
        colors.color_handle_shadow,
        colors.foreground,
    ]
    .map(|color| [color.r, color.g, color.b, color.a])
}

const MAX_STROKES: usize = 32 * 1024;
const MAX_ELLIPSE_SEGMENTS: usize = 512;
// Allow far-offscreen geometry, while preserving enough precision for clipping
// even if a plugin sends coordinates close to the limits of its double.
const MAX_LAYOUT_COORDINATE: f64 = 1.0e9;

#[derive(Debug)]
enum Primitive {
    Line(Point, Point, f32, Color),
    Fill(Vec<Point>, Color),
    Text(String, Point, f32, Color),
}

pub(super) const RASTER_TEXTURE_KEY: &str = "openfx-viewer-overlay";

/// CPU upload source for the one selected Viewer overlay.
pub(super) struct OverlayTextureUpload {
    pub serial: u64,
    pub raster: crate::openfx_host::OpenFxOverlayRaster,
}

enum OverlayPaint {
    Commands(Vec<Primitive>),
    Raster,
}

/// Immutable paint for one accepted Draw and its exact presentation.
pub(crate) struct OpenFxCanvasOverlay {
    texture_key: String,
    projection: OpenFxViewerCanonicalProjection,
    paint: OverlayPaint,
}

impl OpenFxCanvasOverlay {
    pub(crate) fn new(
        texture_key: String,
        projection: OpenFxViewerCanonicalProjection,
        commands: Vec<OverlayCommand>,
        font_size: f32,
    ) -> Option<Self> {
        if !font_size.is_finite() || font_size <= 0.0 {
            return None;
        }
        let mut primitives = Vec::new();
        let mut remaining_strokes = MAX_STROKES;
        for command in commands {
            Self::prepare(
                projection,
                &mut primitives,
                command,
                font_size,
                &mut remaining_strokes,
            )?;
        }
        Some(Self {
            texture_key,
            projection,
            paint: OverlayPaint::Commands(primitives),
        })
    }

    pub(super) fn new_raster(
        texture_key: String,
        projection: OpenFxViewerCanonicalProjection,
        raster: crate::openfx_host::OpenFxOverlayRaster,
    ) -> (Self, OverlayTextureUpload) {
        static NEXT_DRAW: AtomicU64 = AtomicU64::new(1);
        let serial = NEXT_DRAW.fetch_add(1, Ordering::Relaxed);
        let paint = Self {
            texture_key,
            projection,
            paint: OverlayPaint::Raster,
        };
        (paint, OverlayTextureUpload { serial, raster })
    }

    fn prepare(
        projection: OpenFxViewerCanonicalProjection,
        primitives: &mut Vec<Primitive>,
        command: OverlayCommand,
        font_size: f32,
        remaining_strokes: &mut usize,
    ) -> Option<()> {
        let [r, g, b, a] = command.colour;
        let color = Color { r, g, b, a };
        let clip = projection.clip();
        if let Some(text) = command.text {
            let [x, y] = project_point(projection, *command.points.first()?)?;
            let (width, height, baseline) =
                mondrian_ui_widgets::measure_viewer_overlay_text(&text, font_size);
            if [width, height, baseline].iter().any(|metric| !metric.is_finite()) {
                return None;
            }
            let x = x as f32
                - match command.text_alignment & 0x03 {
                    0x02 => width,
                    0x03 => width * 0.5,
                    _ => 0.0,
                };
            let y = y as f32
                - match command.text_alignment & 0x1c {
                    0x08 => height,
                    0x10 => baseline,
                    0x14 => height * 0.5,
                    _ => 0.0,
                };
            let visible = Rect::new(x, y, width, height).intersection(&clip);
            if visible.width > 0.0 && visible.height > 0.0 {
                primitives.push(Primitive::Text(text, Point::new(x, y), font_size, color));
            }
            return Some(());
        }

        let points = match command.primitive {
            3 => {
                let [a, b] = command.points.as_slice() else {
                    return None;
                };
                let corners = [*a, [b[0], a[1]], *b, [a[0], b[1]]];
                project_points(projection, corners)?
            }
            5 => {
                let [a, b] = command.points.as_slice() else {
                    return None;
                };
                ellipse(projection, *a, *b)?
            }
            _ => project_points(projection, command.points)?,
        };
        if matches!(command.primitive, 3 | 4) {
            let polygon = clip_polygon(points, clip);
            let mut triangles = Vec::with_capacity(polygon.len().saturating_sub(2) * 3);
            // The suite specifies GL_POLYGON semantics (a simple convex polygon).
            if let Some(first) = polygon.first() {
                for edge in polygon[1..].windows(2) {
                    triangles.extend([*first, edge[0], edge[1]].map(layout_point));
                }
            }
            if !triangles.is_empty() {
                primitives.push(Primitive::Fill(triangles, color));
            }
            return Some(());
        }

        let density = f64::from(projection.pixels_per_point());
        let width = if command.line_width == 0.0 {
            1.0 / density
        } else {
            f64::from(command.line_width)
        };
        // Excessive widths are outside the precision of the UI renderer.
        if width > MAX_LAYOUT_COORDINATE {
            return None;
        }
        let initial_phase = if command.stipple == 3 { 5.0 } else { 0.0 };
        let mut stroke = Stroke {
            color,
            width,
            density,
            clip,
            pattern: match command.stipple {
                0 => &[],
                1 => &[1.0, 3.0],
                2 => &[5.0, 4.0],
                3 => &[5.0, 4.0],
                4 => &[1.0, 3.0, 5.0, 3.0],
                _ => return None,
            },
            phase: initial_phase,
            remaining: remaining_strokes,
            commands: primitives,
        };
        match command.primitive {
            0 => {
                for pair in points.chunks_exact(2) {
                    stroke.phase = initial_phase;
                    stroke.segment(pair[0], pair[1])?;
                }
            }
            1 | 2 | 5 => {
                for pair in points.windows(2) {
                    stroke.segment(pair[0], pair[1])?;
                }
                if matches!(command.primitive, 2 | 5) {
                    stroke.segment(*points.last()?, *points.first()?)?;
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn encode(&self, encoder: &mut dyn DrawCommandEncoder) {
        match &self.paint {
            OverlayPaint::Commands(commands) => {
                for command in commands {
                    match command {
                        Primitive::Line(a, b, width, color) => {
                            encoder.draw_line(*a, *b, *width, *color)
                        }
                        Primitive::Fill(points, color) => encoder.draw_triangles(points, *color),
                        Primitive::Text(text, point, size, color) => {
                            encoder.draw_text(text, *size, *point, *color)
                        }
                    }
                }
            }
            OverlayPaint::Raster => encoder.draw_external_texture(
                RASTER_TEXTURE_KEY,
                self.projection.clip(),
                Rect::new(0.0, 0.0, 1.0, 1.0),
                Color::WHITE,
            ),
        }
    }
}

impl mondrian_ui_widgets::ViewerCanvasOverlay for OpenFxCanvasOverlay {
    fn paint(
        &self,
        ctx: &mut PaintContext<'_>,
        texture_key: &str,
        geometry: mondrian_ui_widgets::ViewerPresentationGeometry,
    ) {
        if self.texture_key != texture_key
            || !self.projection.matches_view(geometry, ctx.pixels_per_point)
        {
            return;
        }
        ctx.push_clip(geometry.visible_rect);
        self.encode(ctx.encoder);
        ctx.pop_clip();
    }
}

type XY = [f64; 2];

fn layout_point([x, y]: XY) -> Point {
    Point::new(x as f32, y as f32)
}

fn project_point(projection: OpenFxViewerCanonicalProjection, p: XY) -> Option<XY> {
    let point = projection.map_point(p)?;
    point.iter().all(|coord| coord.abs() <= MAX_LAYOUT_COORDINATE).then_some(point)
}

fn project_points(
    projection: OpenFxViewerCanonicalProjection,
    points: impl IntoIterator<Item = XY>,
) -> Option<Vec<XY>> {
    points.into_iter().map(|p| project_point(projection, p)).collect()
}

fn ellipse(projection: OpenFxViewerCanonicalProjection, a: XY, b: XY) -> Option<Vec<XY>> {
    let center = [a[0] * 0.5 + b[0] * 0.5, a[1] * 0.5 + b[1] * 0.5];
    let [x, y] = [
        (b[0] * 0.5 - a[0] * 0.5).abs(),
        (b[1] * 0.5 - a[1] * 0.5).abs(),
    ];
    let origin = project_point(projection, center)?;
    let right = project_point(projection, [center[0] + x, center[1]])?;
    let bottom = project_point(projection, [center[0], center[1] + y])?;
    let pixel_radius = distance(origin, right).hypot(distance(origin, bottom))
        * f64::from(projection.pixels_per_point());
    // A quarter-pixel sagitta under the affine, bounded per command.
    let segments = ((std::f64::consts::PI * (2.0 * pixel_radius).sqrt()).ceil() as usize)
        .clamp(12, MAX_ELLIPSE_SEGMENTS);
    project_points(
        projection,
        (0..segments).map(|index| {
            let angle = std::f64::consts::TAU * index as f64 / segments as f64;
            let (sin, cos) = angle.sin_cos();
            [center[0] + x * cos, center[1] + y * sin]
        }),
    )
}

fn distance(a: XY, b: XY) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn interpolate(a: XY, b: XY, t: f64) -> XY {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn clip_polygon(mut points: Vec<XY>, clip: Rect) -> Vec<XY> {
    let mut next = Vec::new();
    for (axis, edge, sign) in [
        (0, f64::from(clip.x), 1.0),
        (1, f64::from(clip.y), 1.0),
        (0, f64::from(clip.max().x), -1.0),
        (1, f64::from(clip.max().y), -1.0),
    ] {
        let Some(mut previous) = points.last().copied() else {
            break;
        };
        let mut prior = (previous[axis] - edge) * sign;
        for &current in &points {
            let value = (current[axis] - edge) * sign;
            if (prior >= 0.0) != (value >= 0.0) {
                next.push(interpolate(previous, current, prior / (prior - value)));
            }
            if value >= 0.0 {
                next.push(current);
            }
            previous = current;
            prior = value;
        }
        std::mem::swap(&mut points, &mut next);
        next.clear();
    }
    points
}

struct Stroke<'a> {
    color: Color,
    width: f64,
    density: f64,
    clip: Rect,
    pattern: &'static [f64],
    phase: f64,
    remaining: &'a mut usize,
    commands: &'a mut Vec<Primitive>,
}

impl Stroke<'_> {
    fn segment(&mut self, a: XY, b: XY) -> Option<()> {
        let length = distance(a, b) * self.density;
        if length == 0.0 {
            return Some(());
        }
        let period: f64 = self.pattern.iter().sum();
        let phase = self.phase;
        if period > 0.0 {
            self.phase = (phase + length).rem_euclid(period);
        }
        let offset = self.width * 0.5;
        let Some((from, to)) = clip_segment(a, b, self.clip, offset) else {
            return Some(());
        };
        if self.pattern.is_empty() {
            return self.emit(interpolate(a, b, from), interpolate(a, b, to));
        }

        let mut pos = from * length;
        let end = to * length;
        let mut remainder = (phase + pos).rem_euclid(period);
        let mut index = 0;
        while remainder >= self.pattern[index] {
            remainder -= self.pattern[index];
            index += 1;
        }
        let mut size = self.pattern[index] - remainder;
        while pos < end {
            let next = (pos + size).min(end);
            if next <= pos {
                return None;
            }
            if index.is_multiple_of(2) {
                self.emit(
                    interpolate(a, b, pos / length),
                    interpolate(a, b, next / length),
                )?;
            }
            pos = next;
            index = (index + 1) % self.pattern.len();
            size = self.pattern[index];
        }
        Some(())
    }

    fn emit(&mut self, a: XY, b: XY) -> Option<()> {
        *self.remaining = self.remaining.checked_sub(1)?;
        self.commands.push(Primitive::Line(
            layout_point(a),
            layout_point(b),
            self.width as f32,
            self.color,
        ));
        Some(())
    }
}

/// Clip a segment against the canvas, including the stroke radius so visible
/// edge pixels are left for the normal UI scissor.
fn clip_segment(a: XY, b: XY, clip: Rect, radius: f64) -> Option<(f64, f64)> {
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    for (axis, min, max) in [
        (
            0,
            f64::from(clip.x) - radius,
            f64::from(clip.max().x) + radius,
        ),
        (
            1,
            f64::from(clip.y) - radius,
            f64::from(clip.max().y) + radius,
        ),
    ] {
        let delta = b[axis] - a[axis];
        if delta == 0.0 {
            if a[axis] < min || a[axis] > max {
                return None;
            }
            continue;
        }
        let x = (min - a[axis]) / delta;
        let y = (max - a[axis]) / delta;
        lo = lo.max(x.min(y));
        hi = hi.min(x.max(y));
    }
    (lo < hi).then_some((lo, hi))
}
