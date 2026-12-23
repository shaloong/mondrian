//! Direct precision gestures. This module owns only pointer projection and
//! stable-in-view Clip references; the App resolves author-time edit constraints.
use super::*;

/// A completed precision gesture in the Timeline's current frame grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelinePrecisionEdit {
    /// Move one captured cut edge to the requested absolute frame.
    Roll {
        /// Clip whose edge was captured.
        clip_ref: TimelineClipRef,
        /// Fixed edge at the start of the drag.
        edge: TimelineTrimEdge,
        /// Requested cut frame.
        frame: i64,
    },
    /// Shift captured Clip source windows, retaining placement.
    Slip {
        /// Selected view references captured at pointer down.
        clips: Vec<TimelineClipRef>,
        /// Signed source displacement in frame durations.
        delta_frames: i64,
    },
    /// Shift captured Clip placements and their adjacent cuts.
    Slide {
        /// Selected view references captured at pointer down.
        clips: Vec<TimelineClipRef>,
        /// Signed placement displacement in frame durations.
        delta_frames: i64,
    },
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    Roll(TimelineTrimEdge),
    Slip,
    Slide,
}

#[derive(Debug)]
pub(super) struct PrecisionDrag {
    primary: TimelineClipRef,
    clips: Vec<TimelineClipRef>,
    mode: Mode,
    anchor_frame: i64,
    pointer_x: f32,
    delta_frames: i64,
}

impl TimelineTool {
    pub(super) fn is_precision(self) -> bool {
        matches!(self, Self::Roll | Self::Slip | Self::Slide)
    }
}

impl TimelineView {
    pub(super) fn start_precision_drag(&mut self, primary: TimelineClipRef, point: Point) -> bool {
        let Some(clip) = self.clip(primary) else {
            return false;
        };
        if self.track_locked(primary.track_index)
            || !clip.link_group_editable
            || self.on_precision_edit.is_none()
        {
            return false;
        }
        let (mode, anchor_frame) = match self.active_tool {
            TimelineTool::Roll => {
                let Some(edge) = self.hit_clip_edge(primary, point) else {
                    return false;
                };
                let track = &self.tracks[primary.track_index];
                let neighbour = match edge {
                    TimelineTrimEdge::In => primary
                        .clip_index
                        .checked_sub(1)
                        .and_then(|index| track.clips.get(index))
                        .filter(|other| other.end_frame() == clip.start_frame),
                    TimelineTrimEdge::Out => track
                        .clips
                        .get(primary.clip_index + 1)
                        .filter(|other| other.start_frame == clip.end_frame()),
                };
                if neighbour.is_none_or(|other| !other.link_group_editable) {
                    return false;
                }
                let frame = match edge {
                    TimelineTrimEdge::In => clip.start_frame,
                    TimelineTrimEdge::Out => clip.end_frame(),
                };
                (Mode::Roll(edge), frame)
            }
            TimelineTool::Slip => (Mode::Slip, self.x_to_frame(point.x)),
            TimelineTool::Slide => (Mode::Slide, clip.start_frame),
            _ => return false,
        };
        let clips = if clip.selected && !matches!(mode, Mode::Roll(_)) {
            let mut refs = Vec::new();
            for (track_index, track) in self.tracks.iter().enumerate() {
                for (clip_index, clip) in track.clips.iter().enumerate() {
                    if clip.selected {
                        if track.locked || !clip.link_group_editable {
                            return false;
                        }
                        refs.push(TimelineClipRef { track_index, clip_index });
                    }
                }
            }
            refs
        } else {
            vec![primary]
        };
        self.precision_drag = Some(PrecisionDrag {
            primary,
            clips,
            mode,
            anchor_frame,
            pointer_x: point.x,
            delta_frames: 0,
        });
        true
    }

    pub(super) fn drag_precision_to(&mut self, point: Point, ctx: &mut EventContext) {
        let Some(drag) = self.precision_drag.as_ref() else {
            return;
        };
        ctx.set_cursor(match drag.mode {
            Mode::Slide => CursorRequest::Grabbing,
            _ => CursorRequest::EwResize,
        });
        let mut delta = ((point.x - drag.pointer_x) / self.pixels_per_frame).round() as i64;
        if delta == 0 {
            self.precision_drag.as_mut().expect("active precision drag").delta_frames = 0;
            self.set_active_snap(None, ctx);
            ctx.request_repaint();
            return;
        }
        let snap = match drag.mode {
            Mode::Roll(_) => {
                let target = drag.anchor_frame.saturating_add(delta).max(0);
                delta = target.saturating_sub(drag.anchor_frame);
                self.snap_frame(target, Some(drag.primary), true)
            }
            Mode::Slide => {
                let target = drag.anchor_frame.saturating_add(delta).max(0);
                delta = target.saturating_sub(drag.anchor_frame);
                self.clip(drag.primary).and_then(|clip| {
                    self.snap_clip_start_excluding(&drag.clips, target, clip.duration_frames)
                })
            }
            Mode::Slip => None,
        };
        if let Some(snap) = snap {
            delta = snap.frame.saturating_sub(drag.anchor_frame);
        }
        self.precision_drag.as_mut().expect("active precision drag").delta_frames = delta;
        self.set_active_snap(snap, ctx);
        ctx.request_repaint();
    }

    pub(super) fn finish_precision_drag(&mut self, ctx: &mut EventContext) {
        let Some(drag) = self.precision_drag.take() else {
            return;
        };
        self.active_snap = None;
        if drag.delta_frames != 0 {
            let edit = match drag.mode {
                Mode::Roll(edge) => TimelinePrecisionEdit::Roll {
                    clip_ref: drag.primary,
                    edge,
                    frame: drag.anchor_frame.saturating_add(drag.delta_frames).max(0),
                },
                Mode::Slip => TimelinePrecisionEdit::Slip {
                    clips: drag.clips,
                    delta_frames: drag.delta_frames,
                },
                Mode::Slide => TimelinePrecisionEdit::Slide {
                    clips: drag.clips,
                    delta_frames: drag.delta_frames,
                },
            };
            if let Some(factory) = &self.on_precision_edit
                && let Some(action) = factory(edit)
            {
                (ctx.dispatch)(action);
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn paint_precision_drag(&self, ctx: &mut PaintContext) {
        let Some(drag) = &self.precision_drag else {
            return;
        };
        let anchor = self.frame_to_x(drag.anchor_frame);
        let requested = self.frame_to_x(drag.anchor_frame.saturating_add(drag.delta_frames));
        let top = self.track_y(drag.primary.track_index);
        let bottom = top + self.track_height;
        let color = ctx.theme.colors.ring;
        // The guide displays the requested displacement. The authored Clip
        // geometry only changes when the exact source-bounded transaction commits.
        ctx.encoder.draw_line(
            Point::new(anchor, top),
            Point::new(anchor, bottom),
            1.0,
            color_with_alpha(color, 0.35),
        );
        ctx.encoder.draw_line(
            Point::new(requested, top),
            Point::new(requested, bottom),
            2.0,
            color,
        );
        let label = format!("{:+}", drag.delta_frames);
        let font = ctx.theme.typography.metadata.font_size;
        let width = measure_single_line(&label, font).0.ceil() + 12.0;
        let x = requested.clamp(
            self.body_rect.x,
            (self.body_rect.x + self.body_rect.width - width).max(self.body_rect.x),
        );
        let label_rect = Rect::new(x, self.ruler_rect.y + 2.0, width, font + 8.0);
        ctx.encoder.draw_rect(
            label_rect,
            ctx.theme.colors.card,
            ctx.theme.spacing.radius_sm,
        );
        ctx.encoder.draw_text(
            &label,
            font,
            Point::new(x + 6.0, label_rect.y + 4.0),
            ctx.theme.colors.foreground,
        );
    }

    pub(super) fn paint_precision_tool_icon(
        &self,
        ctx: &mut PaintContext,
        rect: Rect,
        tool: TimelineTool,
        color: Color,
    ) {
        let center = rect.center();
        let y = center.y;
        let x = center.x;
        // All three share the horizontal motion arrows. The inner marks
        // identify a cut (Roll), content window (Slip), or placement (Slide).
        for direction in [-1.0_f32, 1.0] {
            let tip = x + direction * 8.0;
            let elbow = x + direction * 5.0;
            ctx.encoder.draw_line(
                Point::new(x + direction * 2.0, y),
                Point::new(tip, y),
                1.2,
                color,
            );
            for offset in [-2.5, 2.5] {
                ctx.encoder.draw_line(
                    Point::new(tip, y),
                    Point::new(elbow, y + offset),
                    1.2,
                    color,
                );
            }
        }
        match tool {
            TimelineTool::Roll => {
                ctx.encoder
                    .draw_line(Point::new(x, y - 6.0), Point::new(x, y + 6.0), 1.5, color)
            }
            TimelineTool::Slip | TimelineTool::Slide => {
                let half_width = if tool == TimelineTool::Slip { 3.0 } else { 5.0 };
                let top = y - 5.0;
                let bottom = y + 5.0;
                for edge_y in [top, bottom] {
                    ctx.encoder.draw_line(
                        Point::new(x - half_width, edge_y),
                        Point::new(x + half_width, edge_y),
                        1.0,
                        color,
                    );
                }
                if tool == TimelineTool::Slide {
                    for edge_x in [x - half_width, x + half_width] {
                        ctx.encoder.draw_line(
                            Point::new(edge_x, top),
                            Point::new(edge_x, bottom),
                            1.0,
                            color,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}
