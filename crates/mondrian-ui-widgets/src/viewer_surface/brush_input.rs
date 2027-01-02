//! Session-local drag for a native Paint stroke.

use mondrian_core::Color;
use mondrian_ui_core::{
    types::{Point, Rect},
    widget::PaintContext,
};

use super::clip_transform::{clip_local_point, transformed_point, ViewerClipTransform};

const MAX_PATH_POINTS: usize = 32_768;
const MIN_POINTER_STEP: f32 = 0.75;

struct Draft {
    path: Vec<[f32; 2]>,
    last: Point,
}

/// One source-local repair outline displayed over the Viewer image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewerRepairGuide {
    pub center: [f32; 2],
    pub normalized_size: [f32; 2],
    pub ellipse: bool,
    pub enabled: bool,
    pub selected: bool,
    pub donor: Option<[f32; 2]>,
}

/// Display-space overlays for repair editing. The immutable source raster is
/// never sampled here, even for the clone cursor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewerRepairOverlay {
    pub patches: Vec<ViewerRepairGuide>,
    pub line_width: u8,
    pub hide_during_edit: bool,
    pub clone_offset: Option<[f32; 2]>,
}

pub(crate) struct BrushInput {
    transform: ViewerClipTransform,
    draft: Option<Draft>,
    guides: ViewerRepairOverlay,
    mesh: Vec<Vec<[f32; 2]>>,
    ink: Color,
    tip_size: Option<[f32; 2]>,
    hover: Option<[f32; 2]>,
}

impl BrushInput {
    pub(crate) fn new(transform: ViewerClipTransform) -> Self {
        Self {
            transform,
            draft: None,
            guides: ViewerRepairOverlay::default(),
            mesh: Vec::new(),
            ink: Color::WHITE,
            tip_size: None,
            hover: None,
        }
    }

    pub(crate) fn set_guides(&mut self, guides: ViewerRepairOverlay) {
        self.guides = guides;
    }

    pub(crate) fn set_mesh(&mut self, mesh: Vec<Vec<[f32; 2]>>, ink: Color, tip_size: [f32; 2]) {
        self.mesh = mesh;
        self.ink = ink;
        self.tip_size = Some(tip_size);
    }

    pub(crate) fn hover(&mut self, canvas: Rect, extent: [f32; 2], pointer: Point) -> bool {
        if self.tip_size.is_none() && self.guides.clone_offset.is_none() {
            return false;
        }
        let hover = self
            .normalized_position(canvas, extent, pointer)
            .filter(|p| canvas.contains(pointer) && p.iter().all(|v| (0.0..=1.0).contains(v)));
        let changed = self.hover != hover;
        self.hover = hover;
        changed
    }

    pub(crate) fn is_drawing(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn begin(
        &mut self,
        canvas: Rect,
        sequence_extent: [f32; 2],
        pointer: Point,
    ) -> bool {
        if !self.transform.editable || !canvas.contains(pointer) {
            return false;
        }
        let Some(uv) = self.normalized_position(canvas, sequence_extent, pointer) else {
            return false;
        };
        if uv.iter().any(|axis| !(0.0..=1.0).contains(axis)) {
            return false;
        }
        self.draft = Some(Draft { path: vec![uv], last: pointer });
        true
    }

    pub(crate) fn extend(
        &mut self,
        canvas: Rect,
        sequence_extent: [f32; 2],
        pointer: Point,
    ) -> bool {
        self.capture(canvas, sequence_extent, pointer, MIN_POINTER_STEP)
    }

    pub(crate) fn finish(
        &mut self,
        canvas: Rect,
        sequence_extent: [f32; 2],
        pointer: Point,
    ) -> Option<Vec<[f32; 2]>> {
        self.capture(canvas, sequence_extent, pointer, 0.0);
        self.draft.take().map(|draft| draft.path)
    }

    pub(crate) fn cancel(&mut self) -> bool {
        self.draft.take().is_some()
    }

    fn capture(
        &mut self,
        canvas: Rect,
        sequence_extent: [f32; 2],
        pointer: Point,
        minimum_screen_distance: f32,
    ) -> bool {
        let Some(uv) = self.normalized_position(canvas, sequence_extent, pointer) else {
            return false;
        };
        let Some(draft) = self.draft.as_mut() else {
            return false;
        };
        let distance = (pointer.x - draft.last.x).hypot(pointer.y - draft.last.y);
        if distance < minimum_screen_distance || draft.path.last() == Some(&uv) {
            return false;
        }
        if draft.path.len() >= MAX_PATH_POINTS {
            return false;
        }
        draft.path.push(uv);
        draft.last = pointer;
        true
    }

    fn normalized_position(
        &self,
        canvas: Rect,
        sequence_extent: [f32; 2],
        pointer: Point,
    ) -> Option<[f32; 2]> {
        let [x, y] = clip_local_point(self.transform, canvas, sequence_extent, pointer)?;
        let [width, height] = self.transform.frame_extent;
        let uv = [x / width, y / height];
        uv.into_iter().all(|axis| (-16.0..=16.0).contains(&axis)).then_some(uv)
    }

    fn visible_guides(&self) -> &[ViewerRepairGuide] {
        if self.guides.hide_during_edit && self.is_drawing() {
            &[]
        } else {
            &self.guides.patches
        }
    }

    fn clone_cursor(&self) -> Option<[f32; 2]> {
        let [x, y] = self.hover?;
        let [dx, dy] = self.guides.clone_offset?;
        let point = [x + dx, y + dy];
        point.into_iter().all(|v| (0.0..=1.0).contains(&v)).then_some(point)
    }

    pub(crate) fn paint(&self, ctx: &mut PaintContext, canvas: Rect, sequence_extent: [f32; 2]) {
        let [width, height] = self.transform.frame_extent;
        let forward_local =
            |point| transformed_point(self.transform, canvas, sequence_extent, point);
        let forward = |[x, y]: [f32; 2]| forward_local([width * x, height * y]);
        for line in &self.mesh {
            for pair in line.windows(2) {
                ctx.encoder.draw_line(forward(pair[0]), forward(pair[1]), 1.0, self.ink);
            }
        }
        let tip =
            self.tip_size
                .zip(self.hover)
                .map(|(normalized_size, center)| ViewerRepairGuide {
                    center,
                    normalized_size,
                    ellipse: true,
                    enabled: true,
                    selected: false,
                    donor: None,
                });
        let width_px = f32::from(self.guides.line_width.clamp(1, 8));
        let accent = Color::from_rgba8(60, 205, 255, 255);
        if let Some(position) = self.clone_cursor() {
            let p = forward(position);
            for [dx, dy] in [[6.0, 0.0], [0.0, 6.0]] {
                let a = Point::new(p.x - dx, p.y - dy);
                let b = Point::new(p.x + dx, p.y + dy);
                ctx.encoder.draw_line(a, b, width_px + 2.0, Color::BLACK);
                ctx.encoder.draw_line(a, b, width_px, accent);
            }
        }
        for guide in self.visible_guides().iter().chain(tip.as_ref()) {
            let [x, y] = [width * guide.center[0], height * guide.center[1]];
            let [rx, ry] = [
                guide.normalized_size[0] * width * 0.5,
                guide.normalized_size[1] * height * 0.5,
            ];
            if guide.selected
                && let Some(donor) = guide.donor
            {
                let a = forward(guide.center);
                let b = forward(donor);
                ctx.encoder.draw_line(a, b, width_px + 2.0, Color::BLACK);
                ctx.encoder.draw_line(a, b, width_px, accent);
            }
            let mut outline = |from, to| {
                let [a, b] = [forward_local(from), forward_local(to)];
                ctx.encoder.draw_line(a, b, width_px + 2.0, Color::BLACK);
                let ink = if guide.selected && guide.enabled {
                    accent
                } else if guide.enabled {
                    Color::WHITE
                } else {
                    Color::from_rgba8(160, 160, 160, 255)
                };
                ctx.encoder.draw_line(a, b, width_px, ink);
            };
            if guide.ellipse {
                const SEGMENTS: u32 = 24;
                let point = |index| {
                    let angle = (index as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
                    [x + angle.cos() * rx, y + angle.sin() * ry]
                };
                for index in 0..SEGMENTS {
                    outline(point(index), point(index + 1));
                }
            } else {
                let corners = [
                    [x - rx, y - ry],
                    [x + rx, y - ry],
                    [x + rx, y + ry],
                    [x - rx, y + ry],
                ];
                for index in 0..corners.len() {
                    outline(corners[index], corners[(index + 1) % corners.len()]);
                }
            }
        }
        let Some(draft) = &self.draft else {
            return;
        };
        for points in draft.path.windows(2) {
            let [a, b] = [forward(points[0]), forward(points[1])];
            ctx.encoder.draw_line(a, b, 3.0, Color::BLACK);
            ctx.encoder.draw_line(a, b, 1.0, Color::WHITE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflected_rotated_gesture_reconstructs_clip_path_and_releases_ordered_points() {
        let transform = ViewerClipTransform {
            frame_extent: [90.0, 60.0],
            position: [160.0, 90.0],
            scale: [-2.0, 0.7],
            rotation_degrees: 35.0,
            anchor: [45.0, 30.0],
            editable: true,
        };
        let canvas = Rect::new(0.0, 0.0, 600.0, 200.0);
        let extent = [320.0, 180.0];
        let to_view = |local| transformed_point(transform, canvas, extent, local);
        let mut input = BrushInput::new(transform);
        assert!(input.begin(canvas, extent, to_view([38.0, 21.0])));
        assert!(!input.extend(canvas, extent, to_view([38.0, 21.0])));
        assert!(input.extend(canvas, extent, to_view([46.0, 27.0])));
        let path = input.finish(canvas, extent, to_view([51.0, 33.0])).unwrap();
        assert_eq!(path.len(), 3);
        for (actual, expected) in path.into_iter().zip([[38.0, 21.0], [46.0, 27.0], [51.0, 33.0]]) {
            assert!((actual[0] - expected[0] / 90.0).abs() < 1.0e-6);
            assert!((actual[1] - expected[1] / 60.0).abs() < 1.0e-6);
        }
        assert!(!input.is_drawing());
    }

    #[test]
    fn repair_overlay_tracks_the_donor_in_source_space_and_hides_only_during_capture() {
        let transform = ViewerClipTransform {
            frame_extent: [128.0, 64.0],
            position: [160.0, 90.0],
            scale: [-1.5, 0.75],
            rotation_degrees: 22.0,
            anchor: [64.0, 32.0],
            editable: true,
        };
        let canvas = Rect::new(0.0, 0.0, 640.0, 360.0);
        let extent = [320.0, 180.0];
        let to_view = |local| transformed_point(transform, canvas, extent, local);
        let point = to_view([64.0, 32.0]);
        let mut input = BrushInput::new(transform);
        input.set_guides(ViewerRepairOverlay {
            patches: vec![ViewerRepairGuide {
                center: [0.5; 2],
                normalized_size: [0.25; 2],
                ellipse: true,
                enabled: true,
                selected: true,
                donor: Some([0.75, 0.25]),
            }],
            hide_during_edit: true,
            line_width: 3,
            clone_offset: Some([0.25, -0.25]),
        });
        assert!(input.hover(canvas, extent, point));
        assert_eq!(input.clone_cursor(), Some([0.75, 0.25]));
        assert_eq!(input.visible_guides().len(), 1);
        assert!(input.begin(canvas, extent, point));
        assert!(input.visible_guides().is_empty());
        assert!(input.cancel());
        assert!(input.visible_guides()[0].selected);
        assert!(input.hover(canvas, extent, to_view([118.0, 32.0])));
        assert_eq!(input.clone_cursor(), None);
    }

    #[test]
    fn a_click_is_one_point_and_cancelling_discards_the_draft() {
        let transform = ViewerClipTransform {
            frame_extent: [160.0, 100.0],
            position: [80.0, 50.0],
            scale: [1.0; 2],
            rotation_degrees: 0.0,
            anchor: [80.0, 50.0],
            editable: true,
        };
        let canvas = Rect::new(0.0, 0.0, 160.0, 100.0);
        let extent = [160.0, 100.0];
        let point = Point::new(80.0, 25.0);
        let mut input = BrushInput::new(transform);
        assert!(input.begin(canvas, extent, point));
        assert!(input.cancel());
        assert!(input.finish(canvas, extent, point).is_none());
        assert!(input.begin(canvas, extent, point));
        assert_eq!(input.finish(canvas, extent, point).unwrap(), [[0.5, 0.25]]);
    }
}
