//! Domain-light Power Window projection and Viewer gesture controller.
//!
//! Geometry stays normalized to the source raster. The controller owns
//! only an in-gesture preview; a completed drag emits one complete shape value
//! and the App authoring transaction remains the sole authority.

use std::cell::OnceCell;

use lyon::math::point;
use lyon::path::Path;
use lyon::tessellation::{BuffersBuilder, FillOptions, FillTessellator, FillVertex, VertexBuffers};
use mondrian_core::mask_data::MAX_MASK_PATH_POINTS;
use mondrian_core::Color;
use mondrian_ui_core::types::{Point, Rect};
use mondrian_ui_core::widget::PaintContext;

use crate::paint::color_with_alpha;

use super::mask_selection::{AnchorSelectionDrag, ViewerMaskSelectionMode};

const HANDLE_RADIUS: f32 = 4.5;
const HIT_RADIUS: f32 = 9.0;
const CURVE_STEPS: usize = 12;

/// One Bezier anchor and its relative incoming/outgoing handles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerPowerWindowBezierPoint {
    /// Normalized anchor position.
    pub position: [f32; 2],
    /// Relative incoming cubic handle.
    pub control_in: [f32; 2],
    /// Relative outgoing cubic handle.
    pub control_out: [f32; 2],
}

/// Power Window geometry presented and edited by the Viewer.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewerPowerWindowShape {
    /// Axis-aligned normalized rectangle.
    Rectangle {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        corner_radius: f32,
    },
    /// Axis-aligned normalized ellipse.
    Ellipse { center: [f32; 2], radii: [f32; 2] },
    /// Cubic Bezier path.
    Bezier {
        points: Vec<ViewerPowerWindowBezierPoint>,
        closed: bool,
    },
}

/// Immutable App projection for one selected Power Window.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerPowerWindow {
    /// Evaluated geometry at the current Clip-local author time.
    pub shape: ViewerPowerWindowShape,
    /// Row-major affine mapping normalized source edges to normalized sequence
    /// edges, including source orientation, sample aspect and Clip transform.
    pub sequence_from_source: [f32; 6],
    /// Whether Viewer gestures may author a replacement shape.
    pub editable: bool,
}

/// One projection for every draw, hit test, selection and inverse drag.
/// Retaining the inverse in f64 avoids subtracting a large screen offset
/// from another rounded normalized coordinate on every pointer move.
#[derive(Clone, Copy)]
pub(super) struct CanvasProjection {
    screen_from_source: [f32; 6],
    inverse_basis: [f64; 4],
}

impl ViewerPowerWindow {
    fn projection(&self, canvas: Rect) -> Option<CanvasProjection> {
        CanvasProjection::new(canvas, self.sequence_from_source)
    }
}

impl CanvasProjection {
    pub(super) fn new(canvas: Rect, sequence_from_source: [f32; 6]) -> Option<Self> {
        if canvas.width <= 0. || canvas.height <= 0. {
            return None;
        }
        let screen_from_source = mondrian_core::compose_picture_affine(
            [canvas.width, 0., canvas.x, 0., canvas.height, canvas.y],
            sequence_from_source,
        )?;
        let [a, b, _, c, d, _] = screen_from_source.map(f64::from);
        let det = a * d - b * c;
        // Reject collapsed or nearly parallel axes. A reflection has a valid
        // negative determinant, and an isotropic small zoom is well conditioned.
        let norm = a.hypot(c).max(b.hypot(d));
        if det.abs() <= f64::from(f32::EPSILON) * norm * norm {
            return None;
        }
        Some(CanvasProjection {
            screen_from_source,
            inverse_basis: [d, -b, -c, a].map(|v| v / det),
        })
    }
}

impl CanvasProjection {
    fn screen(self, [x, y]: [f32; 2]) -> Point {
        let [a, b, tx, c, d, ty] = self.screen_from_source;
        Point::new(a * x + b * y + tx, c * x + d * y + ty)
    }

    pub(super) fn source(self, p: Point) -> Option<[f32; 2]> {
        let [a, b, c, d] = self.inverse_basis;
        let x = f64::from(p.x) - f64::from(self.screen_from_source[2]);
        let y = f64::from(p.y) - f64::from(self.screen_from_source[5]);
        let local = [(a * x + b * y) as f32, (c * x + d * y) as f32];
        local.iter().all(|v| v.is_finite()).then_some(local)
    }
}

/// Viewer-only colors and visibility; independent of the authored mask matte.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerMaskOverlayStyle {
    /// `None` uses the current UI theme accent.
    pub color: Option<Color>,
    /// Opacity of the closed-shape fill, in percent. Zero skips fill entirely.
    pub fill_opacity_percent: u8,
    /// Whether to paint the shape's outline; editing handles remain visible.
    pub show_outline: bool,
}

impl Default for ViewerMaskOverlayStyle {
    fn default() -> Self {
        Self {
            color: None,
            fill_opacity_percent: 0,
            show_outline: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handle {
    Body,
    RectangleCorner(usize),
    EllipseCenter,
    EllipseRadiusX,
    EllipseRadiusY,
    BezierAnchor(usize),
    BezierControlIn(usize),
    BezierControlOut(usize),
}

#[derive(Debug)]
struct DragState {
    handle: Handle,
    origin_pointer: [f32; 2],
    origin_shape: ViewerPowerWindowShape,
}

enum Gesture {
    Geometry(DragState),
    AnchorSelection(AnchorSelectionDrag),
}

/// Stateful gesture preview for one immutable author projection.
pub(crate) struct PowerWindowEditor {
    authored: ViewerPowerWindow,
    preview: ViewerPowerWindowShape,
    hovered: Option<Handle>,
    gesture: Option<Gesture>,
    selection_mode: ViewerMaskSelectionMode,
    selected: Vec<usize>,
    style: ViewerMaskOverlayStyle,
    fill_triangles: OnceCell<Vec<[f32; 2]>>,
}

impl PowerWindowEditor {
    pub(crate) fn new(authored: ViewerPowerWindow) -> Self {
        Self {
            preview: authored.shape.clone(),
            authored,
            hovered: None,
            gesture: None,
            selection_mode: ViewerMaskSelectionMode::default(),
            selected: Vec::new(),
            style: ViewerMaskOverlayStyle::default(),
            fill_triangles: OnceCell::new(),
        }
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.gesture.is_some()
    }

    pub(super) fn set_selection_mode(&mut self, mode: ViewerMaskSelectionMode) {
        self.selection_mode = mode;
    }

    pub(super) fn set_style(&mut self, style: ViewerMaskOverlayStyle) {
        self.style = style;
    }

    fn set_preview(&mut self, shape: ViewerPowerWindowShape) {
        if self.preview != shape {
            self.preview = shape;
            self.fill_triangles.take();
        }
    }

    pub(super) fn selected_anchors(&self) -> &[usize] {
        &self.selected
    }

    pub(super) fn restore_selected_anchors(&mut self, mut selection: Vec<usize>) {
        if !self.authored.editable || self.is_dragging() {
            return;
        }
        if let ViewerPowerWindowShape::Bezier { points, .. } = &self.authored.shape {
            selection.retain(|&index| index < points.len());
            selection.sort_unstable();
            selection.dedup();
            self.selected = selection;
        }
    }

    pub(super) fn start_anchor_selection(&mut self, canvas: Rect, point: Point) -> bool {
        if !self.authored.editable
            || self.authored.projection(canvas).is_none()
            || self.is_dragging()
            || !canvas.contains(point)
            || !matches!(self.preview, ViewerPowerWindowShape::Bezier { .. })
        {
            return false;
        }
        let Some(selection) = AnchorSelectionDrag::start(self.selection_mode, point) else {
            return false;
        };
        self.hovered = None;
        self.gesture = Some(Gesture::AnchorSelection(selection));
        true
    }

    /// Split the nearest visible cubic without changing the rendered outline.
    /// Called by the Viewer for Alt+click; one completed shape is committed.
    pub(crate) fn insert_bezier_point(
        &mut self,
        canvas: Rect,
        point: Point,
    ) -> Option<ViewerPowerWindowShape> {
        if !self.authored.editable || self.is_dragging() || !canvas.contains(point) {
            return None;
        }
        let canvas = self.authored.projection(canvas)?;
        let ViewerPowerWindowShape::Bezier { points, closed } = &self.preview else {
            return None;
        };
        if points.len() < 2 || points.len() >= MAX_MASK_PATH_POINTS {
            return None;
        }
        if points.iter().any(|anchor| {
            distance_squared(canvas.screen(anchor.position), point) <= HIT_RADIUS * HIT_RADIUS
        }) {
            return None;
        }
        let (segment, t) = nearest_bezier_segment(points, *closed, canvas, point)?;
        let mut shape = self.preview.clone();
        let ViewerPowerWindowShape::Bezier { points, .. } = &mut shape else {
            return None;
        };
        split_bezier_segment(points, segment, t);
        self.selected.clear();
        self.set_preview(shape.clone());
        Some(shape)
    }

    pub(crate) fn pointer_down(&mut self, canvas: Rect, point: Point) -> bool {
        if !self.authored.editable || self.is_dragging() || !canvas.contains(point) {
            return false;
        }
        let Some(canvas) = self.authored.projection(canvas) else {
            return false;
        };
        let Some(origin_pointer) = canvas.source(point) else {
            return false;
        };
        let Some(handle) = self.hit_test(canvas, point) else {
            return false;
        };
        if let Handle::BezierAnchor(index) = handle
            && self.selected.binary_search(&index).is_err()
        {
            self.selected.clear();
            self.selected.push(index);
        }
        self.gesture = Some(Gesture::Geometry(DragState {
            handle,
            origin_pointer,
            origin_shape: self.preview.clone(),
        }));
        self.hovered = Some(handle);
        true
    }

    pub(crate) fn pointer_move(&mut self, canvas: Rect, point: Point) -> bool {
        let Some(canvas) = self.authored.projection(canvas) else {
            return self.is_dragging();
        };
        match &mut self.gesture {
            Some(Gesture::Geometry(drag)) => {
                if let Some(source) = canvas.source(point) {
                    let shape = dragged_shape(drag, source, &self.selected);
                    self.set_preview(shape);
                }
                return true;
            }
            Some(Gesture::AnchorSelection(selection)) => {
                selection.track(point);
                return true;
            }
            None => {}
        }
        let hovered = self.hit_test(canvas, point);
        if hovered == self.hovered {
            return hovered.is_some();
        }
        self.hovered = hovered;
        true
    }

    pub(crate) fn pointer_up(
        &mut self,
        canvas: Rect,
        point: Point,
    ) -> Option<ViewerPowerWindowShape> {
        let Some(canvas) = self.authored.projection(canvas) else {
            self.cancel();
            return None;
        };
        match self.gesture.take()? {
            Gesture::Geometry(drag) => {
                let Some(source) = canvas.source(point) else {
                    self.set_preview(self.authored.shape.clone());
                    return None;
                };
                self.set_preview(dragged_shape(&drag, source, &self.selected));
                self.hovered = self.hit_test(canvas, point);
                (self.preview != self.authored.shape).then(|| self.preview.clone())
            }
            Gesture::AnchorSelection(selection) => {
                if let ViewerPowerWindowShape::Bezier { points, .. } = &self.preview
                    && let Some(indices) =
                        selection.finish(point, points.iter().map(|p| canvas.screen(p.position)))
                {
                    self.selected = indices;
                }
                self.hovered = self.hit_test(canvas, point);
                None
            }
        }
    }

    pub(crate) fn cancel(&mut self) -> bool {
        let was_dragging = self.gesture.take().is_some();
        let was_hovering = self.hovered.take().is_some();
        let changed = was_dragging || was_hovering || self.preview != self.authored.shape;
        self.set_preview(self.authored.shape.clone());
        changed
    }

    pub(crate) fn paint(&self, ctx: &mut PaintContext, canvas: Rect) {
        let Some(canvas) = self.authored.projection(canvas) else {
            return;
        };
        let accent = self.style.color.unwrap_or(ctx.theme.colors.accent);
        let fill_opacity = f32::from(self.style.fill_opacity_percent.min(100)) / 100.0;
        if fill_opacity > 0.0 {
            let triangles = self.fill_triangles.get_or_init(|| overlay_triangles(&self.preview));
            if !triangles.is_empty() {
                let vertices: Vec<_> = triangles.iter().map(|&p| canvas.screen(p)).collect();
                ctx.encoder.draw_triangles(&vertices, color_with_alpha(accent, fill_opacity));
            }
        }
        let muted = color_with_alpha(ctx.theme.colors.foreground, 0.72);
        if let Some(Gesture::AnchorSelection(selection)) = &self.gesture {
            selection.for_each_edge(|a, b| ctx.encoder.draw_line(a, b, 1.0, accent));
        }
        match &self.preview {
            ViewerPowerWindowShape::Rectangle { x, y, width, height, corner_radius } => {
                let corners = rectangle_corners(*x, *y, *width, *height);
                if self.style.show_outline {
                    paint_polyline(
                        ctx,
                        canvas,
                        &rectangle_outline(*x, *y, *width, *height, *corner_radius),
                        true,
                        accent,
                    );
                }
                for (index, point) in corners.into_iter().enumerate() {
                    paint_handle(
                        ctx,
                        canvas.screen(point),
                        self.hovered == Some(Handle::RectangleCorner(index)),
                        accent,
                    );
                }
            }
            ViewerPowerWindowShape::Ellipse { center, radii } => {
                if self.style.show_outline {
                    paint_polyline(
                        ctx,
                        canvas,
                        &ellipse_polyline(*center, *radii),
                        true,
                        accent,
                    );
                }
                for (handle, point) in [
                    (Handle::EllipseCenter, *center),
                    (Handle::EllipseRadiusX, [center[0] + radii[0], center[1]]),
                    (Handle::EllipseRadiusY, [center[0], center[1] + radii[1]]),
                ] {
                    if handle != Handle::EllipseCenter {
                        ctx.encoder.draw_line(
                            canvas.screen(*center),
                            canvas.screen(point),
                            1.0,
                            muted,
                        );
                    }
                    paint_handle(
                        ctx,
                        canvas.screen(point),
                        self.hovered == Some(handle),
                        accent,
                    );
                }
            }
            ViewerPowerWindowShape::Bezier { points, closed } => {
                if self.style.show_outline {
                    paint_polyline(
                        ctx,
                        canvas,
                        &bezier_polyline(points, *closed),
                        false,
                        accent,
                    );
                }
                for (index, point) in points.iter().enumerate() {
                    let anchor = point.position;
                    let control_in = add(anchor, point.control_in);
                    let control_out = add(anchor, point.control_out);
                    for (handle, control) in [
                        (Handle::BezierControlIn(index), control_in),
                        (Handle::BezierControlOut(index), control_out),
                    ] {
                        ctx.encoder.draw_line(
                            canvas.screen(anchor),
                            canvas.screen(control),
                            1.0,
                            muted,
                        );
                        paint_handle(
                            ctx,
                            canvas.screen(control),
                            self.hovered == Some(handle),
                            muted,
                        );
                    }
                    paint_handle(
                        ctx,
                        canvas.screen(anchor),
                        self.hovered == Some(Handle::BezierAnchor(index))
                            || self.selected.binary_search(&index).is_ok(),
                        accent,
                    );
                }
            }
        }
    }

    fn hit_test(&self, canvas: CanvasProjection, point: Point) -> Option<Handle> {
        let handles = shape_handles(&self.preview);
        handles
            .into_iter()
            .filter_map(|(handle, normalized)| {
                let distance = distance_squared(canvas.screen(normalized), point);
                (distance <= HIT_RADIUS * HIT_RADIUS).then_some((handle, distance))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(handle, _)| handle)
            .or_else(|| {
                shape_contains_or_near(&self.preview, canvas.source(point)?, canvas)
                    .then_some(Handle::Body)
            })
    }
}

fn dragged_shape(
    drag: &DragState,
    pointer: [f32; 2],
    selected: &[usize],
) -> ViewerPowerWindowShape {
    if pointer == drag.origin_pointer {
        return drag.origin_shape.clone();
    }
    let delta = sub(pointer, drag.origin_pointer);
    let mut shape = drag.origin_shape.clone();
    match (&mut shape, drag.handle) {
        (ViewerPowerWindowShape::Rectangle { x, y, .. }, Handle::Body) => {
            *x += delta[0];
            *y += delta[1];
        }
        (
            ViewerPowerWindowShape::Rectangle { x, y, width, height, .. },
            Handle::RectangleCorner(index),
        ) => {
            let corners = rectangle_corners(*x, *y, *width, *height);
            let opposite = corners[(index + 2) % 4];
            *x = pointer[0].min(opposite[0]);
            *y = pointer[1].min(opposite[1]);
            *width = (pointer[0] - opposite[0]).abs();
            *height = (pointer[1] - opposite[1]).abs();
        }
        (ViewerPowerWindowShape::Ellipse { center, .. }, Handle::Body | Handle::EllipseCenter) => {
            center[0] += delta[0];
            center[1] += delta[1];
        }
        (ViewerPowerWindowShape::Ellipse { center, radii }, Handle::EllipseRadiusX) => {
            radii[0] = (pointer[0] - center[0]).abs();
        }
        (ViewerPowerWindowShape::Ellipse { center, radii }, Handle::EllipseRadiusY) => {
            radii[1] = (pointer[1] - center[1]).abs();
        }
        (ViewerPowerWindowShape::Bezier { points, .. }, Handle::Body) => {
            for point in points {
                point.position = add(point.position, delta);
            }
        }
        (ViewerPowerWindowShape::Bezier { points, .. }, Handle::BezierAnchor(index)) => {
            let indices = if selected.contains(&index) {
                selected
            } else {
                std::slice::from_ref(&index)
            };
            for &i in indices {
                if let Some(point) = points.get_mut(i) {
                    point.position = add(point.position, delta);
                }
            }
        }
        (ViewerPowerWindowShape::Bezier { points, .. }, Handle::BezierControlIn(index)) => {
            if let Some(point) = points.get_mut(index) {
                point.control_in = sub(pointer, point.position);
            }
        }
        (ViewerPowerWindowShape::Bezier { points, .. }, Handle::BezierControlOut(index)) => {
            if let Some(point) = points.get_mut(index) {
                point.control_out = sub(pointer, point.position);
            }
        }
        _ => {}
    }
    shape
}

fn shape_handles(shape: &ViewerPowerWindowShape) -> Vec<(Handle, [f32; 2])> {
    match shape {
        ViewerPowerWindowShape::Rectangle { x, y, width, height, .. } => {
            rectangle_corners(*x, *y, *width, *height)
                .into_iter()
                .enumerate()
                .map(|(index, point)| (Handle::RectangleCorner(index), point))
                .collect()
        }
        ViewerPowerWindowShape::Ellipse { center, radii } => vec![
            (Handle::EllipseCenter, *center),
            (Handle::EllipseRadiusX, [center[0] + radii[0], center[1]]),
            (Handle::EllipseRadiusY, [center[0], center[1] + radii[1]]),
        ],
        ViewerPowerWindowShape::Bezier { points, .. } => points
            .iter()
            .enumerate()
            .flat_map(|(index, point)| {
                [
                    (Handle::BezierAnchor(index), point.position),
                    (
                        Handle::BezierControlIn(index),
                        add(point.position, point.control_in),
                    ),
                    (
                        Handle::BezierControlOut(index),
                        add(point.position, point.control_out),
                    ),
                ]
            })
            .collect(),
    }
}

fn shape_contains_or_near(
    shape: &ViewerPowerWindowShape,
    point: [f32; 2],
    canvas: CanvasProjection,
) -> bool {
    match shape {
        ViewerPowerWindowShape::Rectangle { x, y, width, height, .. } => {
            point[0] >= *x && point[0] <= *x + *width && point[1] >= *y && point[1] <= *y + *height
        }
        ViewerPowerWindowShape::Ellipse { center, radii } => {
            if radii[0] <= f32::EPSILON || radii[1] <= f32::EPSILON {
                return false;
            }
            let dx = (point[0] - center[0]) / radii[0];
            let dy = (point[1] - center[1]) / radii[1];
            dx * dx + dy * dy <= 1.0
        }
        ViewerPowerWindowShape::Bezier { points, closed } => {
            let mut polygon = bezier_polyline(points, *closed);
            if *closed && point_in_polygon(point, &polygon) {
                return true;
            }
            // Keep the open-curve hit tolerance in pixels at every zoom.
            for p in &mut polygon {
                let screen = canvas.screen(*p);
                *p = [screen.x, screen.y];
            }
            let p = canvas.screen(point);
            polyline_distance_squared([p.x, p.y], &polygon) <= HIT_RADIUS * HIT_RADIUS
        }
    }
}

fn rectangle_corners(x: f32, y: f32, width: f32, height: f32) -> [[f32; 2]; 4] {
    [
        [x, y],
        [x + width, y],
        [x + width, y + height],
        [x, y + height],
    ]
}

fn rectangle_outline(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Vec<[f32; 2]> {
    let radius = radius.min(width.min(height) * 0.5).max(0.0);
    if radius == 0.0 {
        return rectangle_corners(x, y, width, height).to_vec();
    }
    let centers = [
        [x + width - radius, y + radius],
        [x + width - radius, y + height - radius],
        [x + radius, y + height - radius],
        [x + radius, y + radius],
    ];
    centers
        .into_iter()
        .enumerate()
        .flat_map(|(corner, center)| {
            (0..=8).map(move |step| {
                let angle = (corner as f32 - 1.0 + step as f32 / 8.0) * std::f32::consts::FRAC_PI_2;
                [
                    center[0] + radius * angle.cos(),
                    center[1] + radius * angle.sin(),
                ]
            })
        })
        .collect()
}

fn overlay_triangles(shape: &ViewerPowerWindowShape) -> Vec<[f32; 2]> {
    let polygon = match shape {
        ViewerPowerWindowShape::Rectangle { x, y, width, height, corner_radius } => {
            rectangle_outline(*x, *y, *width, *height, *corner_radius)
        }
        ViewerPowerWindowShape::Ellipse { center, radii } => ellipse_polyline(*center, *radii),
        ViewerPowerWindowShape::Bezier { points, closed: true } if points.len() >= 2 => {
            // Cap display-only tessellation input while retaining every anchor.
            let steps = (8192 / points.len()).clamp(1, CURVE_STEPS);
            let mut polygon = bezier_polyline_with_steps(points, true, steps);
            polygon.pop(); // The closed tessellation path supplies this edge.
            polygon
        }
        _ => return Vec::new(),
    };
    if polygon.len() < 3 || polygon.iter().flatten().any(|v| !v.is_finite() || v.abs() > 16384.0) {
        return Vec::new();
    }
    let mut builder = Path::builder();
    builder.begin(point(polygon[0][0], polygon[0][1]));
    for &[x, y] in &polygon[1..] {
        builder.line_to(point(x, y));
    }
    builder.end(true);
    // Use a bounded vertex index type; pathological self-intersections may fall
    // back to the outline rather than growing the display cache without bound.
    let mut mesh = VertexBuffers::<[f32; 2], u16>::new();
    if FillTessellator::new()
        .tessellate_path(
            &builder.build(),
            &FillOptions::default().with_tolerance(0.0001),
            &mut BuffersBuilder::new(&mut mesh, |vertex: FillVertex| {
                let p = vertex.position();
                [p.x, p.y]
            }),
        )
        .is_err()
    {
        return Vec::new();
    }
    mesh.indices.into_iter().map(|i| mesh.vertices[usize::from(i)]).collect()
}

fn ellipse_polyline(center: [f32; 2], radii: [f32; 2]) -> Vec<[f32; 2]> {
    (0..48)
        .map(|index| {
            let angle = index as f32 / 48.0 * std::f32::consts::TAU;
            [
                center[0] + radii[0] * angle.cos(),
                center[1] + radii[1] * angle.sin(),
            ]
        })
        .collect()
}

fn bezier_polyline(points: &[ViewerPowerWindowBezierPoint], closed: bool) -> Vec<[f32; 2]> {
    bezier_polyline_with_steps(points, closed, CURVE_STEPS)
}

fn bezier_polyline_with_steps(
    points: &[ViewerPowerWindowBezierPoint],
    closed: bool,
    steps: usize,
) -> Vec<[f32; 2]> {
    if points.len() < 2 {
        return points.iter().map(|point| point.position).collect();
    }
    let pair_count = if closed {
        points.len()
    } else {
        points.len() - 1
    };
    let mut output = Vec::with_capacity(pair_count * steps + 1);
    output.push(points[0].position);
    for index in 0..pair_count {
        let next = (index + 1) % points.len();
        for step in 1..=steps {
            output.push(cubic(
                points[index],
                points[next],
                step as f32 / steps as f32,
            ));
        }
    }
    output
}

fn nearest_bezier_segment(
    points: &[ViewerPowerWindowBezierPoint],
    closed: bool,
    canvas: CanvasProjection,
    pointer: Point,
) -> Option<(usize, f32)> {
    let segment_count = if closed {
        points.len()
    } else {
        points.len().saturating_sub(1)
    };
    let mut nearest = None::<(usize, f32, f32)>;
    for segment in 0..segment_count {
        let next = (segment + 1) % points.len();
        let mut previous = canvas.screen(points[segment].position);
        for step in 1..=CURVE_STEPS {
            let current = canvas.screen(cubic(
                points[segment],
                points[next],
                step as f32 / CURVE_STEPS as f32,
            ));
            let delta_x = current.x - previous.x;
            let delta_y = current.y - previous.y;
            let length_squared = delta_x * delta_x + delta_y * delta_y;
            let fraction = if length_squared > f32::EPSILON {
                (((pointer.x - previous.x) * delta_x + (pointer.y - previous.y) * delta_y)
                    / length_squared)
                    .clamp(0.0, 1.0)
            } else {
                0.0
            };
            let projected = Point::new(
                previous.x + fraction * delta_x,
                previous.y + fraction * delta_y,
            );
            let distance = distance_squared(pointer, projected);
            if nearest.is_none_or(|(_, _, best)| distance < best) {
                let t = ((step - 1) as f32 + fraction) / CURVE_STEPS as f32;
                nearest = Some((segment, t, distance));
            }
            previous = current;
        }
    }
    nearest.and_then(|(segment, t, distance)| {
        (distance <= HIT_RADIUS * HIT_RADIUS && (0.001..=0.999).contains(&t))
            .then_some((segment, t))
    })
}

fn split_bezier_segment(points: &mut Vec<ViewerPowerWindowBezierPoint>, segment: usize, t: f32) {
    let next = (segment + 1) % points.len();
    let start = points[segment];
    let end = points[next];
    let p0 = start.position;
    let p1 = add(start.position, start.control_out);
    let p2 = add(end.position, end.control_in);
    let p3 = end.position;
    let q0 = lerp(p0, p1, t);
    let q1 = lerp(p1, p2, t);
    let q2 = lerp(p2, p3, t);
    let r0 = lerp(q0, q1, t);
    let r1 = lerp(q1, q2, t);
    let position = lerp(r0, r1, t);
    points[segment].control_out = sub(q0, p0);
    points[next].control_in = sub(q2, p3);
    points.insert(
        segment + 1,
        ViewerPowerWindowBezierPoint {
            position,
            control_in: sub(r0, position),
            control_out: sub(r1, position),
        },
    );
}

fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn cubic(a: ViewerPowerWindowBezierPoint, b: ViewerPowerWindowBezierPoint, t: f32) -> [f32; 2] {
    let inverse = 1.0 - t;
    let p0 = a.position;
    let p1 = add(a.position, a.control_out);
    let p2 = add(b.position, b.control_in);
    let p3 = b.position;
    [
        p0[0] * inverse.powi(3)
            + 3.0 * p1[0] * inverse.powi(2) * t
            + 3.0 * p2[0] * inverse * t * t
            + p3[0] * t.powi(3),
        p0[1] * inverse.powi(3)
            + 3.0 * p1[1] * inverse.powi(2) * t
            + 3.0 * p2[1] * inverse * t * t
            + p3[1] * t.powi(3),
    ]
}

fn paint_polyline(
    ctx: &mut PaintContext,
    canvas: CanvasProjection,
    points: &[[f32; 2]],
    closed: bool,
    color: mondrian_core::Color,
) {
    for pair in points.windows(2) {
        ctx.encoder
            .draw_line(canvas.screen(pair[0]), canvas.screen(pair[1]), 1.5, color);
    }
    if closed && points.len() > 2 {
        ctx.encoder.draw_line(
            canvas.screen(points[points.len() - 1]),
            canvas.screen(points[0]),
            1.5,
            color,
        );
    }
}

fn paint_handle(ctx: &mut PaintContext, point: Point, hovered: bool, color: mondrian_core::Color) {
    let radius = if hovered {
        HANDLE_RADIUS + 1.5
    } else {
        HANDLE_RADIUS
    };
    ctx.encoder.draw_rect(
        Rect::new(
            point.x - radius,
            point.y - radius,
            radius * 2.0,
            radius * 2.0,
        ),
        if hovered {
            ctx.theme.colors.foreground
        } else {
            color
        },
        radius,
    );
}

fn add(left: [f32; 2], right: [f32; 2]) -> [f32; 2] {
    [left[0] + right[0], left[1] + right[1]]
}

fn sub(left: [f32; 2], right: [f32; 2]) -> [f32; 2] {
    [left[0] - right[0], left[1] - right[1]]
}

fn distance_squared(left: Point, right: Point) -> f32 {
    (left.x - right.x).powi(2) + (left.y - right.y).powi(2)
}

fn point_in_polygon(point: [f32; 2], polygon: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let mut previous = polygon.last().copied().unwrap_or(point);
    for current in polygon.iter().copied() {
        if ((current[1] > point[1]) != (previous[1] > point[1]))
            && point[0]
                < (previous[0] - current[0]) * (point[1] - current[1]) / (previous[1] - current[1])
                    + current[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

fn polyline_distance_squared(point: [f32; 2], polyline: &[[f32; 2]]) -> f32 {
    polyline
        .windows(2)
        .map(|pair| point_segment_distance_squared(point, pair[0], pair[1]))
        .fold(f32::INFINITY, f32::min)
}

fn point_segment_distance_squared(point: [f32; 2], start: [f32; 2], end: [f32; 2]) -> f32 {
    let segment = sub(end, start);
    let length = segment[0] * segment[0] + segment[1] * segment[1];
    if length <= f32::EPSILON {
        let delta = sub(point, start);
        return delta[0] * delta[0] + delta[1] * delta[1];
    }
    let from_start = sub(point, start);
    let t = ((from_start[0] * segment[0] + from_start[1] * segment[1]) / length).clamp(0.0, 1.0);
    let nearest = [start[0] + segment[0] * t, start[1] + segment[1] * t];
    let delta = sub(point, nearest);
    delta[0] * delta[0] + delta[1] * delta[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_point_close(actual: [f32; 2], expected: [f32; 2]) {
        assert!(
            (actual[0] - expected[0]).abs() < 1.0e-6,
            "x: {actual:?} != {expected:?}"
        );
        assert!(
            (actual[1] - expected[1]).abs() < 1.0e-6,
            "y: {actual:?} != {expected:?}"
        );
    }

    #[test]
    fn splitting_a_cubic_adds_one_control_point_without_changing_its_outline() {
        let start = ViewerPowerWindowBezierPoint {
            position: [0.15, 0.25],
            control_in: [0.0, 0.0],
            control_out: [0.25, -0.1],
        };
        let end = ViewerPowerWindowBezierPoint {
            position: [0.85, 0.75],
            control_in: [-0.2, 0.15],
            control_out: [0.0, 0.0],
        };
        let mut points = vec![start, end];
        let split = 0.37;
        split_bezier_segment(&mut points, 0, split);
        assert_eq!(points.len(), 3);
        for index in 0..=100 {
            let original_t = index as f32 / 100.0;
            let actual = if original_t <= split {
                cubic(points[0], points[1], original_t / split)
            } else {
                cubic(points[1], points[2], (original_t - split) / (1.0 - split))
            };
            let expected = cubic(start, end, original_t);
            assert!((actual[0] - expected[0]).abs() < 1.0e-5);
            assert!((actual[1] - expected[1]).abs() < 1.0e-5);
        }
    }

    #[test]
    fn splitting_the_closing_cubic_keeps_the_closed_outline_continuous() {
        let mut points = vec![
            ViewerPowerWindowBezierPoint {
                position: [0.2, 0.2],
                control_in: [-0.05, 0.04],
                control_out: [0.0, 0.0],
            },
            ViewerPowerWindowBezierPoint {
                position: [0.8, 0.2],
                control_in: [0.0, 0.0],
                control_out: [0.0, 0.0],
            },
            ViewerPowerWindowBezierPoint {
                position: [0.6, 0.8],
                control_in: [0.0, 0.0],
                control_out: [-0.08, -0.03],
            },
        ];
        let closing_start = points[2];
        let closing_end = points[0];
        let original = cubic(closing_start, closing_end, 0.41);
        split_bezier_segment(&mut points, 2, 0.41);
        assert_eq!(points.len(), 4);
        assert_point_close(points[3].position, original);
        for index in 0..=100 {
            let t = index as f32 / 100.0;
            let before = if t <= 0.41 {
                cubic(points[2], points[3], t / 0.41)
            } else {
                cubic(points[3], points[0], (t - 0.41) / 0.59)
            };
            let expected = cubic(closing_start, closing_end, t);
            assert!((before[0] - expected[0]).abs() < 1.0e-5);
            assert!((before[1] - expected[1]).abs() < 1.0e-5);
        }
    }

    #[test]
    fn insertion_requires_editability_and_a_visible_path_segment() {
        let shape = ViewerPowerWindowShape::Bezier {
            points: vec![
                ViewerPowerWindowBezierPoint {
                    position: [0.2, 0.5],
                    control_in: [0.0, 0.0],
                    control_out: [0.2, 0.0],
                },
                ViewerPowerWindowBezierPoint {
                    position: [0.8, 0.5],
                    control_in: [-0.2, 0.0],
                    control_out: [0.0, 0.0],
                },
            ],
            closed: false,
        };
        let canvas = Rect::new(0.0, 0.0, 200.0, 100.0);
        let mut editor = PowerWindowEditor::new(ViewerPowerWindow {
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
            shape: shape.clone(),
            editable: true,
        });
        assert!(editor.insert_bezier_point(canvas, Point::new(100.0, 20.0)).is_none());
        assert!(editor.insert_bezier_point(canvas, Point::new(40.0, 50.0)).is_none());
        assert_eq!(editor.preview, shape);
        let Some(ViewerPowerWindowShape::Bezier { points, .. }) =
            editor.insert_bezier_point(canvas, Point::new(100.0, 50.0))
        else {
            panic!("inserted Bezier point");
        };
        assert_eq!(points.len(), 3);
        assert_point_close(points[1].position, [0.5, 0.5]);

        let mut locked = PowerWindowEditor::new(ViewerPowerWindow {
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
            shape,
            editable: false,
        });
        assert!(locked.insert_bezier_point(canvas, Point::new(100.0, 50.0)).is_none());
    }

    #[test]
    fn rectangle_corner_drag_keeps_non_negative_extent() {
        let drag = DragState {
            handle: Handle::RectangleCorner(0),
            origin_pointer: [0.2, 0.2],
            origin_shape: ViewerPowerWindowShape::Rectangle {
                x: 0.2,
                y: 0.2,
                width: 0.4,
                height: 0.4,
                corner_radius: 0.0,
            },
        };
        let ViewerPowerWindowShape::Rectangle { x, y, width, height, .. } =
            dragged_shape(&drag, [0.8, 0.9], &[])
        else {
            panic!("rectangle expected");
        };
        assert_point_close([x, y], [0.6, 0.6]);
        assert_point_close([width, height], [0.2, 0.3]);
    }

    #[test]
    fn bezier_anchor_drag_preserves_relative_handles() {
        let point = ViewerPowerWindowBezierPoint {
            position: [0.2, 0.3],
            control_in: [-0.1, 0.0],
            control_out: [0.1, 0.0],
        };
        let drag = DragState {
            handle: Handle::BezierAnchor(0),
            origin_pointer: point.position,
            origin_shape: ViewerPowerWindowShape::Bezier { points: vec![point], closed: true },
        };
        let ViewerPowerWindowShape::Bezier { points, .. } = dragged_shape(&drag, [0.4, 0.5], &[])
        else {
            panic!("Bezier expected");
        };
        assert_eq!(points[0].position, [0.4, 0.5]);
        assert_eq!(points[0].control_in, point.control_in);
        assert_eq!(points[0].control_out, point.control_out);
    }

    #[test]
    fn ellipse_radius_handles_edit_one_axis_without_moving_center() {
        let origin_shape =
            ViewerPowerWindowShape::Ellipse { center: [0.5, 0.5], radii: [0.2, 0.3] };
        for (handle, pointer, expected_radii) in [
            (Handle::EllipseRadiusX, [0.85, 0.1], [0.35, 0.3]),
            (Handle::EllipseRadiusY, [0.1, 0.9], [0.2, 0.4]),
        ] {
            let drag = DragState {
                handle,
                origin_pointer: [0.0, 0.0],
                origin_shape: origin_shape.clone(),
            };
            let ViewerPowerWindowShape::Ellipse { center, radii } =
                dragged_shape(&drag, pointer, &[])
            else {
                panic!("ellipse expected");
            };
            assert_point_close(center, [0.5, 0.5]);
            assert_point_close(radii, expected_radii);
        }
    }

    #[test]
    fn bezier_control_drag_writes_relative_handle_only() {
        let point = ViewerPowerWindowBezierPoint {
            position: [0.4, 0.5],
            control_in: [-0.1, 0.0],
            control_out: [0.1, 0.0],
        };
        let drag = DragState {
            handle: Handle::BezierControlOut(0),
            origin_pointer: [0.5, 0.5],
            origin_shape: ViewerPowerWindowShape::Bezier { points: vec![point], closed: false },
        };
        let ViewerPowerWindowShape::Bezier { points, .. } = dragged_shape(&drag, [0.65, 0.7], &[])
        else {
            panic!("Bezier expected");
        };
        assert_eq!(points[0].position, point.position);
        assert_eq!(points[0].control_in, point.control_in);
        assert_point_close(points[0].control_out, [0.25, 0.2]);
    }

    #[test]
    fn open_bezier_does_not_treat_implicit_polygon_interior_as_body() {
        let shape = ViewerPowerWindowShape::Bezier {
            points: vec![
                ViewerPowerWindowBezierPoint {
                    position: [0.2, 0.2],
                    control_in: [0.0, 0.0],
                    control_out: [0.0, 0.0],
                },
                ViewerPowerWindowBezierPoint {
                    position: [0.8, 0.2],
                    control_in: [0.0, 0.0],
                    control_out: [0.0, 0.0],
                },
                ViewerPowerWindowBezierPoint {
                    position: [0.5, 0.8],
                    control_in: [0.0, 0.0],
                    control_out: [0.0, 0.0],
                },
            ],
            closed: false,
        };

        let projection = ViewerPowerWindow {
            shape: shape.clone(),
            editable: true,
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
        }
        .projection(Rect::new(0., 0., 500., 400.))
        .unwrap();
        assert!(!shape_contains_or_near(&shape, [0.5, 0.4], projection));
        assert!(shape_contains_or_near(&shape, [0.5, 0.2], projection));
    }

    #[test]
    fn polygon_hit_test_handles_edges_with_negative_vertical_direction() {
        let polygon = [[0.2, 0.2], [0.8, 0.2], [0.8, 0.8], [0.2, 0.8]];

        assert!(point_in_polygon([0.5, 0.5], &polygon));
        assert!(!point_in_polygon([0.1, 0.5], &polygon));
        assert!(!point_in_polygon([0.9, 0.5], &polygon));
    }

    #[test]
    fn power_window_invalid_projection_cancels_without_fabricating_a_drag() {
        let window = ViewerPowerWindow {
            shape: ViewerPowerWindowShape::Ellipse { center: [0.5; 2], radii: [0.2; 2] },
            editable: true,
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
        };
        let canvas = Rect::new(5., 7., 300., 200.);
        let center = canvas.center();
        for sequence_from_source in [
            [1., 1., 0., 1., 1., 0.],
            [0., 0., 0.5, 0., 1., 0.],
            [1., 0., f32::NAN, 0., 1., 0.],
        ] {
            let mut editor = PowerWindowEditor::new(ViewerPowerWindow {
                sequence_from_source,
                ..window.clone()
            });
            assert!(!editor.pointer_down(canvas, center));
            assert!(!editor.is_dragging());
        }
        let mut editor = PowerWindowEditor::new(window.clone());
        assert!(editor.pointer_down(canvas, center));
        assert!(editor.pointer_move(canvas, Point::new(100., 120.)));
        assert_ne!(editor.preview, window.shape);
        assert!(editor.pointer_up(Rect::new(0., 0., 0., 200.), center).is_none());
        assert_eq!(editor.preview, window.shape);
        assert!(!editor.is_dragging());
    }

    #[test]
    fn power_window_projected_bezier_selection_and_split_stay_in_source_space() {
        let anchor = |x| ViewerPowerWindowBezierPoint {
            position: [x, 0.5],
            control_in: [0.; 2],
            control_out: [0.; 2],
        };
        let mut editor = PowerWindowEditor::new(ViewerPowerWindow {
            shape: ViewerPowerWindowShape::Bezier {
                points: vec![anchor(0.25), anchor(0.75)],
                closed: false,
            },
            editable: true,
            sequence_from_source: [0., -0.5, 0.625, 0.5, 0., 0.125],
        });
        let canvas = Rect::new(10., 20., 400., 400.);
        assert!(editor.start_anchor_selection(canvas, Point::new(144., 104.)));
        assert!(editor.pointer_up(canvas, Point::new(176., 136.)).is_none());
        assert_eq!(editor.selected_anchors(), &[0]);
        assert!(editor.insert_bezier_point(canvas, Point::new(210., 220.)).is_none());
        let Some(ViewerPowerWindowShape::Bezier { points, .. }) =
            editor.insert_bezier_point(canvas, Point::new(160., 170.))
        else {
            panic!("split projected segment");
        };
        assert_point_close(points[1].position, [0.5, 0.5]);
    }

    #[test]
    fn readonly_editor_refuses_gesture_and_emits_no_shape() {
        let canvas = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut editor = PowerWindowEditor::new(ViewerPowerWindow {
            sequence_from_source: [1., 0., 0., 0., 1., 0.],
            shape: ViewerPowerWindowShape::Rectangle {
                x: 0.2,
                y: 0.2,
                width: 0.4,
                height: 0.4,
                corner_radius: 0.0,
            },
            editable: false,
        });

        assert!(!editor.pointer_down(canvas, Point::new(20.0, 20.0)));
        assert!(!editor.is_dragging());
        assert_eq!(editor.pointer_up(canvas, Point::new(40.0, 40.0)), None);
    }
}
