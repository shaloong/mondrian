//! Polygonal support for physical hatch lines. Each oriented slab and join
//! contributes positive winding, so overlapping segments paint a single band.
use super::{
    account_visits, push_bounded, ControlledMaskPathStrokeError, Crossing, Edge, EdgeCap, EdgeJoin,
    FillArea, MaskOp, MaskPathStrokeError, ScribbleHatch, Work,
    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
};
use crate::mask_path_stroke::{
    checked_position, interpolate, Vertex, MASK_PATH_STROKE_FLATNESS, MASK_PATH_STROKE_MAX_PATHS,
};
use glam::DVec2;

#[derive(Default)]
pub(super) struct Boundaries {
    pub(super) edges: Vec<Edge>,
}

pub(super) struct Ribbon<'a> {
    pub(super) points: &'a [Vertex],
    pub(super) interval: (f64, f64),
    pub(super) owner: u16,
    pub(super) closed: bool,
}

impl Boundaries {
    fn edge(
        &mut self,
        a: DVec2,
        b: DVec2,
        owner: u16,
        ring: u32,
    ) -> Result<(), MaskPathStrokeError> {
        let increasing = a.y <= b.y;
        let (low, high) = if increasing { (a, b) } else { (b, a) };
        push_bounded(
            &mut self.edges,
            Edge { low, high, increasing, owner, ring },
            MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
            "scribble edges",
        )
    }

    pub(super) fn add_interior<E>(
        &mut self,
        vertices: &[Vertex],
        project: impl Fn(DVec2) -> DVec2,
        owner: u16,
        work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
    ) -> Result<(), ControlledMaskPathStrokeError<E>> {
        // Suppress retraced lines before floating-point projection separates
        // coincident crossings on a rotated scan axis.
        if vertices.len() < 4 {
            return Ok(());
        }
        let start = self.edges.len();
        let origin = vertices[0].point;
        let axis = vertices[1].point - origin;
        let mut non_collinear = false;
        for pair in vertices.windows(2) {
            work.tick()?;
            non_collinear |= axis.perp_dot(pair[1].point - origin) != 0.;
            self.edge(
                project(pair[0].point),
                project(pair[1].point),
                owner,
                start as u32,
            )?;
        }
        if !non_collinear {
            self.edges.truncate(start);
        }
        Ok(())
    }

    fn polygon(&mut self, points: &[DVec2], owner: u16) -> Result<(), MaskPathStrokeError> {
        let ring = self.edges.len() as u32;
        let origin = points[0];
        let area = points.windows(2).map(|p| (p[0] - origin).perp_dot(p[1] - origin)).sum::<f64>();
        if area == 0. {
            return Ok(());
        }
        let mut a = points[points.len() - 1];
        for &b in points {
            checked_position(b)?;
            if a != b {
                if area > 0. {
                    self.edge(a, b, owner, ring)?;
                } else {
                    self.edge(b, a, owner, ring)?;
                }
            }
            a = b;
        }
        if area < 0. {
            self.edges[ring as usize..].reverse();
        }
        Ok(())
    }

    // Maximum radius is 1000px. At 0.125px sagitta, a semicircle
    // requires at most 100 segments; include its two ends and center.
    fn sector(
        &mut self,
        center: DVec2,
        start: DVec2,
        end: DVec2,
        angle: f64,
        owner: u16,
    ) -> Result<(), MaskPathStrokeError> {
        let radius = start.length();
        let step = 2. * (1. - MASK_PATH_STROKE_FLATNESS / radius).clamp(-1., 1.).acos();
        let count = (angle.abs() / step).ceil().max(1.) as usize;
        let mut points = [center; 104];
        if count + 3 > points.len() {
            return Err(MaskPathStrokeError::BudgetExceeded {
                resource: "scribble arc",
                limit: points.len() - 3,
            });
        }
        points[1] = center + start;
        for i in 1..count {
            let (sin, cos) = (angle * i as f64 / count as f64).sin_cos();
            points[i + 1] = center + start * cos + start.perp() * sin;
        }
        points[count + 1] = center + end;
        self.polygon(&points[..count + 2], owner)
    }

    fn cap(
        &mut self,
        p: DVec2,
        outward: DVec2,
        radius: f64,
        kind: EdgeCap,
        owner: u16,
    ) -> Result<(), MaskPathStrokeError> {
        let n = outward.perp() * radius;
        match kind {
            EdgeCap::Butt => Ok(()),
            EdgeCap::Round => self.sector(p, -n, n, std::f64::consts::PI, owner),
            EdgeCap::Projecting => {
                let q = p + outward * radius;
                self.polygon(&[p - n, q - n, q + n, p + n], owner)
            }
        }
    }

    fn join(
        &mut self,
        p: DVec2,
        directions: [DVec2; 2],
        sides: [f64; 2],
        hatch: &ScribbleHatch,
        owner: u16,
    ) -> Result<(), MaskPathStrokeError> {
        let [incoming, outgoing] = directions;
        let cross = incoming.perp_dot(outgoing);
        let dot = incoming.dot(outgoing);
        let offset = if cross > 0. { sides[0] } else { sides[1] };
        if offset == 0. || (cross == 0. && dot > 0.) {
            return Ok(());
        }
        let a = incoming.perp() * offset;
        let b = outgoing.perp() * offset;
        match hatch.join {
            EdgeJoin::Round => self.sector(p, a, b, cross.atan2(dot), owner),
            EdgeJoin::Miter if 1. + dot > 0. => {
                let tip = (a + b) / (1. + dot);
                if tip.length() <= offset.abs() * f64::from(hatch.miter_limit) {
                    self.polygon(&[p, p + a, p + tip, p + b], owner)
                } else {
                    self.polygon(&[p, p + a, p + b], owner)
                }
            }
            EdgeJoin::Miter | EdgeJoin::Bevel => self.polygon(&[p, p + a, p + b], owner),
        }
    }

    pub(super) fn add_ribbon<E>(
        &mut self,
        ribbon: Ribbon<'_>,
        project: impl Fn(DVec2) -> DVec2,
        hatch: &ScribbleHatch,
        work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
    ) -> Result<(), ControlledMaskPathStrokeError<E>> {
        let Ribbon { points, interval: (lo, hi), owner, closed } = ribbon;
        if hi <= lo || points.len() < 2 {
            return Ok(());
        }
        let width = f64::from(hatch.edge_width);
        let left = [-width, 0.];
        let right = [0., width];
        // The raster y axis points down. Positive signed area means
        // clockwise, with the interior to the right of each directed edge.
        let sides = match hatch.fill {
            FillArea::Left => left,
            FillArea::Right => right,
            FillArea::Inside | FillArea::Outside => {
                let mut area = 0.;
                for pair in points.windows(2) {
                    work.tick()?;
                    area +=
                        (pair[0].point - points[0].point).perp_dot(pair[1].point - points[0].point);
                }
                if (area >= 0.) == (hatch.fill == FillArea::Inside) {
                    right
                } else {
                    left
                }
            }
            FillArea::Centered => [-width / 2., width / 2.],
            FillArea::Interior => unreachable!("interior uses the original contour"),
        };
        let mut first = None;
        let mut last = None;
        for pair in points.windows(2) {
            work.tick()?;
            let (u, v) = (lo.max(pair[0].distance), hi.min(pair[1].distance));
            if v <= u {
                continue;
            }
            let a = project(if u == pair[0].distance {
                pair[0].point
            } else {
                interpolate(pair[0], pair[1], u)
            });
            let b = project(if v == pair[1].distance {
                pair[1].point
            } else {
                interpolate(pair[0], pair[1], v)
            });
            let Some(dir) = (b - a).try_normalize() else {
                continue;
            };
            let [l, r] = sides.map(|d| dir.perp() * d);
            self.polygon(&[a + l, b + l, b + r, a + r], owner)?;
            if let Some((_, prev)) = last {
                self.join(a, [prev, dir], sides, hatch, owner)?;
            } else {
                first = Some((a, dir));
            }
            last = Some((b, dir));
        }
        if let (Some((p, start)), Some((q, end))) = (first, last) {
            if closed && lo == 0. && hi == points[points.len() - 1].distance {
                self.join(p, [end, start], sides, hatch, owner)?;
            } else if hatch.fill == FillArea::Centered {
                self.cap(p, -start, width / 2., hatch.cap, owner)?;
                self.cap(q, end, width / 2., hatch.cap, owner)?;
            }
        }
        Ok(())
    }
}

/// Collapse coincident events before advancing the visible interval. No
/// extra crossing buffer, and no slivers on shared polygon boundaries.
pub(super) fn visible_crossings<E>(
    hits: &mut Vec<Crossing>,
    edges: &[Edge],
    hatch: &ScribbleHatch,
    visits: &mut usize,
    work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
) -> Result<(), ControlledMaskPathStrokeError<E>> {
    let count = hatch.operations.len().max(1);
    let mut winding = [0i32; MASK_PATH_STROKE_MAX_PATHS];
    let contains = |value: i32| {
        if hatch.fill == FillArea::Interior {
            value & 1 != 0
        } else {
            value != 0
        }
    };
    let mut previous = false;
    let mut cursor = 0;
    let mut written = 0;
    while cursor < hits.len() {
        let hit = hits[cursor];
        while cursor < hits.len() && hits[cursor].point.x == hit.point.x {
            work.tick()?;
            let edge = edges[hits[cursor].edge];
            winding[usize::from(edge.owner)] += if edge.increasing { 1 } else { -1 };
            cursor += 1;
        }
        account_visits(visits, count)?;
        let mut active = contains(winding[0]);
        for (op, &value) in hatch.operations.iter().zip(&winding).skip(1) {
            let inside = contains(value);
            active = match op {
                MaskOp::Add => active || inside,
                MaskOp::Subtract => active && !inside,
                MaskOp::Intersect => active && inside,
                MaskOp::Difference => active != inside,
            };
        }
        if active != previous {
            hits[written] = hit;
            written += 1;
        }
        previous = active;
    }
    hits.truncate(written);
    Ok(())
}
