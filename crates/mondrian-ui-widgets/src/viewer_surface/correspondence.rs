//! Direct editing of a pair of aligned, closed contours.
//! The owner supplies tessellated geometry with physical arc coordinates.
//! Picking is done after projection so the hit target stays in screen pixels.

use super::{clip_transform::transformed_point, color_with_alpha, ViewerClipTransform};
use mondrian_core::MaskCorrespondencePoints;
use mondrian_editor_state::Action;
use mondrian_ui_core::types::{Point, Rect};
use mondrian_ui_core::widget::PaintContext;
use std::sync::Arc;

const PICK_DISTANCE: f32 = 8.0;

/// One vertex in pre-transform Clip pixels, with normalized arc distance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewerContourVertex {
    pub local: [f32; 2],
    pub arc: f64,
}

/// Two polylines in common winding. The closing vertex repeats arc zero at one.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerCorrespondence {
    pub transform: ViewerClipTransform,
    pub paths: [Arc<[ViewerContourVertex]>; 2],
    pub points: MaskCorrespondencePoints,
}

/// Owner action emitted on release of a valid, changed set.
pub type CorrespondenceAction = dyn Fn(MaskCorrespondencePoints) -> Action;

pub(super) struct Editor {
    model: ViewerCorrespondence,
    on_edit: Box<CorrespondenceAction>,
    drag: Option<Drag>,
}

struct Drag {
    contour: usize,
    index: usize,
    down: Point,
    initial: MaskCorrespondencePoints,
    preview: Option<MaskCorrespondencePoints>,
}

struct Projection<'a> {
    model: &'a ViewerCorrespondence,
    canvas: Rect,
    source: [f32; 2],
}

impl Projection<'_> {
    fn screen(&self, v: ViewerContourVertex) -> Point {
        transformed_point(self.model.transform, self.canvas, self.source, v.local)
    }

    fn handle(&self, contour: usize, arc: f32) -> Point {
        let arc = f64::from(arc);
        let path = &self.model.paths[contour];
        let i = path.partition_point(|v| v.arc <= arc).clamp(1, path.len() - 1);
        let (a, b) = (path[i - 1], path[i]);
        let t = ((arc - a.arc) / (b.arc - a.arc)) as f32;
        let (a, b) = (self.screen(a), self.screen(b));
        Point::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y))
    }

    fn nearest(&self, contour: usize, pointer: Point) -> Option<(f32, f32)> {
        self.model.paths[contour]
            .windows(2)
            .filter_map(|edge| {
                let (a, b) = (self.screen(edge[0]), self.screen(edge[1]));
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let length = dx * dx + dy * dy;
                if length <= 0. || !length.is_finite() {
                    return None;
                }
                let t = (((pointer.x - a.x) * dx + (pointer.y - a.y) * dy) / length).clamp(0., 1.);
                let distance = (a.x + t * dx - pointer.x).hypot(a.y + t * dy - pointer.y);
                let arc = (edge[0].arc + f64::from(t) * (edge[1].arc - edge[0].arc)) as f32;
                distance.is_finite().then_some((distance, if arc >= 1. { 0. } else { arc }))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }
}

impl Editor {
    pub(super) fn new(
        model: ViewerCorrespondence,
        on_edit: Box<CorrespondenceAction>,
    ) -> Option<Self> {
        if model.paths.iter().any(|path| {
            path.len() < 4
                || path[0].arc != 0.0
                || path.last().is_none_or(|end| end.arc != 1.0)
                || path.windows(2).any(|edge| edge[1].arc <= edge[0].arc)
                || path
                    .iter()
                    .any(|v| !v.arc.is_finite() || v.local.iter().any(|p| !p.is_finite()))
        }) {
            return None;
        }
        Some(Self { model, on_edit, drag: None })
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.is_some()
    }
    pub(super) fn cancel(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub(super) fn begin(
        &mut self,
        canvas: Rect,
        source: [f32; 2],
        pointer: Point,
        prefer_destination: bool,
    ) -> bool {
        if !self.model.transform.editable
            || !canvas.contains(pointer)
            || self.drag.is_some()
            || source.iter().any(|n| *n <= 0.)
            || self.model.transform.scale.contains(&0.)
        {
            return false;
        }
        let projection = Projection { model: &self.model, canvas, source };
        let order = if prefer_destination { [1, 0] } else { [0, 1] };
        let mut best = PICK_DISTANCE;
        let mut handle = None;
        for contour in order {
            for (index, pair) in self.model.points.points().iter().enumerate() {
                let arc = if contour == 0 {
                    pair.source
                } else {
                    pair.destination
                };
                let p = projection.handle(contour, arc);
                let distance = (pointer.x - p.x).hypot(pointer.y - p.y);
                if distance < best {
                    best = distance;
                    handle = Some((contour, index));
                }
            }
        }
        let (contour, index, initial) = if let Some((contour, index)) = handle {
            (contour, index, self.model.points.clone())
        } else {
            let Some((contour, (_, arc))) = order
                .into_iter()
                .filter_map(|side| projection.nearest(side, pointer).map(|hit| (side, hit)))
                .filter(|(_, (distance, _))| *distance < PICK_DISTANCE)
                .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0))
            else {
                return false;
            };
            let Some(points) = self.model.points.with_inserted_at(contour == 0, arc) else {
                return false;
            };
            (contour, points.points().len() - 1, points)
        };
        self.drag = Some(Drag {
            contour,
            index,
            down: pointer,
            preview: Some(initial.clone()),
            initial,
        });
        true
    }

    pub(super) fn update(&mut self, canvas: Rect, source: [f32; 2], pointer: Point) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if (pointer.x - drag.down.x).hypot(pointer.y - drag.down.y) < 1.0 {
            drag.preview = Some(drag.initial.clone());
            return;
        }
        let projection = Projection { model: &self.model, canvas, source };
        drag.preview = projection.nearest(drag.contour, pointer).and_then(|(_, arc)| {
            let mut points = drag.initial.points().to_vec();
            if drag.contour == 0 {
                points[drag.index].source = arc;
            } else {
                points[drag.index].destination = arc;
            }
            MaskCorrespondencePoints::new(points).ok()
        });
    }

    pub(super) fn finish(
        &mut self,
        canvas: Rect,
        source: [f32; 2],
        pointer: Point,
    ) -> Option<Action> {
        self.update(canvas, source, pointer);
        let points = self.drag.take()?.preview?;
        (points != self.model.points).then(|| (self.on_edit)(points))
    }

    pub(super) fn paint(&self, ctx: &mut PaintContext, canvas: Rect, source: [f32; 2]) {
        if source.iter().any(|n| *n <= 0.) {
            return;
        }
        let projection = Projection { model: &self.model, canvas, source };
        let colors = [ctx.theme.colors.accent, ctx.theme.colors.warning];
        for (path, color) in self.model.paths.iter().zip(colors) {
            for edge in path.windows(2) {
                ctx.encoder.draw_line(
                    projection.screen(edge[0]),
                    projection.screen(edge[1]),
                    1.3,
                    color,
                );
            }
        }
        let points = self
            .drag
            .as_ref()
            .and_then(|d| d.preview.as_ref())
            .unwrap_or(&self.model.points);
        for (index, pair) in points.points().iter().enumerate() {
            let a = projection.handle(0, pair.source);
            let b = projection.handle(1, pair.destination);
            ctx.encoder.draw_line(a, b, 1., color_with_alpha(colors[0], 0.65));
            for (side, point) in [a, b].into_iter().enumerate() {
                let active = self.drag.as_ref().filter(|d| d.index == index && d.contour == side);
                let radius = if active.is_some() { 6. } else { 4. };
                let color = if active.is_some_and(|d| d.preview.is_none()) {
                    ctx.theme.colors.error
                } else {
                    colors[side]
                };
                ctx.encoder.draw_rect(
                    Rect::new(point.x - radius, point.y - radius, 2. * radius, 2. * radius),
                    color,
                    if side == 0 { 0. } else { radius },
                );
            }
        }
    }
}
