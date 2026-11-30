//! Physical-grid hatch layout, shared by the scalar and device brush renderers.

use super::{
    flatten_shape, push_bounded, record_primitive, ControlledMaskPathStrokeError,
    MaskPathStrokeControls, MaskPathStrokeError, MaskPathStrokePrimitive, Work,
    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES, MASK_PATH_STROKE_MAX_PRIMITIVES,
};
use crate::mask::MaskShape;
use glam::DVec2;
use std::{
    hash::{Hash, Hasher},
    mem::size_of,
};

const MAX_ROWS: usize = MASK_PATH_STROKE_MAX_PRIMITIVES;
const MAX_EDGE_VISITS: usize = 8 * 1024 * 1024;
const CURVE_STEPS: usize = 4;
const MAX_TURN_EDGES: usize = 64;
pub(crate) const SCRIBBLE_MIN_SIZE: f32 = 0.099_990_845;

pub(super) const EXTRA_PREPARE_BYTES: usize = 2
    * MASK_PATH_STROKE_MAX_FLATTENED_VERTICES
    * (size_of::<Edge>() + 2 * size_of::<usize>() + size_of::<Crossing>())
    + 2 * MASK_PATH_STROKE_MAX_PRIMITIVES * size_of::<Segment>();

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScribbleHatch {
    pub(crate) angle: f32,
    pub(crate) spacing: f32,
    pub(crate) spacing_variation: f32,
    pub(crate) curvature: f32,
    pub(crate) curvature_variation: f32,
    pub(crate) seed: u32,
}

impl ScribbleHatch {
    pub(crate) fn hash_signature(self, state: &mut impl Hasher) {
        [
            self.angle,
            self.spacing,
            self.spacing_variation,
            self.curvature,
            self.curvature_variation,
        ]
        .map(f32::to_bits)
        .hash(state);
        self.seed.hash(state);
    }
}

#[derive(Clone, Copy)]
struct Edge {
    low: DVec2,
    high: DVec2,
    increasing: bool,
}

impl Edge {
    fn distance_bound(self, left: f64, right: f64, y: f64) -> f64 {
        let dx = (left - self.low.x.max(self.high.x))
            .max(self.low.x.min(self.high.x) - right)
            .max(0.0);
        let dy = (self.low.y - y).max(y - self.high.y).max(0.0);
        dx.hypot(dy)
    }
}

#[derive(Clone, Copy)]
struct Crossing {
    point: DVec2,
    edge: usize,
}

struct Segment {
    start: DVec2,
    end: DVec2,
    distance: f64,
    length: f64,
}

#[derive(Default)]
struct HatchPath {
    segments: Vec<Segment>,
    length: f64,
}

impl HatchPath {
    fn push(&mut self, start: DVec2, end: DVec2) -> Result<(), MaskPathStrokeError> {
        let length = start.distance(end);
        if length > 0.0 {
            push_bounded(
                &mut self.segments,
                Segment { start, end, distance: self.length, length },
                MASK_PATH_STROKE_MAX_PRIMITIVES,
                "scribble segments",
            )?;
            self.length += length;
        }
        Ok(())
    }

    fn append_span(
        &mut self,
        start: f64,
        end: f64,
        row: f64,
        bow: f64,
    ) -> Result<(), MaskPathStrokeError> {
        if bow == 0.0 {
            return self.push(DVec2::new(start, row), DVec2::new(end, row));
        }
        let at = |t| DVec2::new(start + t * (end - start), row + 4.0 * t * (1.0 - t) * bow);
        for index in 0..CURVE_STEPS {
            self.push(
                at(index as f64 / CURVE_STEPS as f64),
                at((index + 1) as f64 / CURVE_STEPS as f64),
            )?;
        }
        Ok(())
    }

    // Follow the actual contour between the end of one scan line and the next.
    // A candidate that leaves the strip belongs to a different zigzag run.
    fn append_turn(
        &mut self,
        edges: &[Edge],
        from: Crossing,
        to: Crossing,
        limit: f64,
    ) -> Result<(), MaskPathStrokeError> {
        let forward = edges[from.edge].increasing;
        let mut edge_id = from.edge;
        let mut points = [from.point; MAX_TURN_EDGES + 1];
        let mut length = 0.0;
        for index in 1..points.len() {
            let edge = edges[edge_id];
            let arrived = edge_id == to.edge;
            let point = if arrived {
                to.point
            } else if forward == edge.increasing {
                edge.high
            } else {
                edge.low
            };
            let previous = points[index - 1];
            length += point.distance(previous);
            if point.y < previous.y || point.y > to.point.y || length > limit {
                break;
            }
            points[index] = point;
            if arrived {
                for pair in points[..=index].windows(2) {
                    self.push(pair[0], pair[1])?;
                }
                break;
            }
            edge_id = if forward {
                (edge_id + 1) % edges.len()
            } else {
                (edge_id + edges.len() - 1) % edges.len()
            };
        }
        Ok(())
    }
}

pub(super) fn make_primitives<E>(
    shapes: &[MaskShape],
    extent: DVec2,
    controls: MaskPathStrokeControls,
    hatch: ScribbleHatch,
    work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
) -> Result<Vec<MaskPathStrokePrimitive>, ControlledMaskPathStrokeError<E>> {
    if !hatch.angle.is_finite()
        || !(SCRIBBLE_MIN_SIZE..=200.0).contains(&hatch.spacing)
        || !(0.0..=200.0).contains(&hatch.spacing_variation)
        || !(0.0..=1.0).contains(&hatch.curvature)
        || !(0.0..=1.0).contains(&hatch.curvature_variation)
        || !(1..=1000).contains(&hatch.seed)
    {
        return Err(MaskPathStrokeError::InvalidGeometry {
            reason: "invalid scribble layout controls",
        }
        .into());
    }
    let [shape] = shapes else {
        return Err(MaskPathStrokeError::InvalidGeometry {
            reason: "scribble needs one closed mask",
        }
        .into());
    };
    let mut vertices = Vec::new();
    let contour = flatten_shape(shape, extent, &mut vertices, work)?;
    if !contour.closed {
        return Err(MaskPathStrokeError::InvalidGeometry {
            reason: "scribble needs a closed mask",
        }
        .into());
    }
    let (sin, cos) = f64::from(hatch.angle).rem_euclid(360.0).to_radians().sin_cos();
    let along = DVec2::new(cos, sin);
    let across = DVec2::new(-sin, cos);
    let project = |p: DVec2| DVec2::new(p.dot(along), p.dot(across));
    let unproject = |p: DVec2| along * p.x + across * p.y;
    let mut edges = Vec::new();
    for pair in vertices[contour.start..contour.end].windows(2) {
        work.tick()?;
        let a = project(pair[0].point);
        let b = project(pair[1].point);
        let increasing = a.y <= b.y;
        let (low, high) = if increasing { (a, b) } else { (b, a) };
        push_bounded(
            &mut edges,
            Edge { low, high, increasing },
            MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
            "scribble edges",
        )?;
    }
    drop(vertices);
    let mut order = Vec::new();
    order
        .try_reserve_exact(edges.len())
        .map_err(|_| MaskPathStrokeError::AllocationFailed { resource: "scribble edge order" })?;
    order.extend(0..edges.len());
    order.sort_unstable_by(|&a, &b| edges[a].low.y.total_cmp(&edges[b].low.y));
    let Some(&first) = order.first() else {
        return Ok(Vec::new());
    };
    let first = edges[first];
    let spacing = f64::from(hatch.spacing);
    let jitter = f64::from(hatch.spacing_variation).min(spacing * 0.45);
    let first_row = ((first.low.y - jitter) / spacing - 0.5).ceil() as i64;
    let max_y = edges.iter().map(|edge| edge.high.y).fold(first.high.y, f64::max);
    let last_row = ((max_y + jitter) / spacing - 0.5).floor() as i64;
    if last_row - first_row >= MAX_ROWS as i64 {
        return Err(MaskPathStrokeError::BudgetExceeded {
            resource: "scribble rows",
            limit: MAX_ROWS,
        }
        .into());
    }
    let max_bow = spacing * 0.4;
    let mut active: Vec<usize> = Vec::new();
    let mut hits = Vec::new();
    let mut next_edge = 0;
    let mut visits = 0usize;
    let mut path = HatchPath::default();
    let mut previous = None;
    for index in first_row..=last_row {
        work.tick()?;
        let rand = |salt| noise(hatch.seed, index, salt);
        let row = (index as f64 + 0.5) * spacing + rand(0) * jitter;
        let signed_curvature = (f64::from(hatch.curvature)
            + rand(1) * f64::from(hatch.curvature_variation))
        .clamp(0.0, 1.0)
            * if index.rem_euclid(2) == 0 { 1.0 } else { -1.0 };
        let band = max_bow * signed_curvature.abs();
        // Keep the scan window monotone even when individual bow amplitudes vary.
        active.retain(|&id| edges[id].high.y >= row - max_bow);
        while let Some(&id) = order.get(next_edge).filter(|&&id| edges[id].low.y <= row + max_bow) {
            work.tick()?;
            if edges[id].high.y >= row - max_bow {
                push_bounded(
                    &mut active,
                    id,
                    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
                    "scribble active edges",
                )?;
            }
            next_edge += 1;
        }
        hits.clear();
        account_visits(&mut visits, active.len())?;
        for &id in &active {
            work.tick()?;
            let edge = edges[id];
            if edge.low.y <= row && row < edge.high.y {
                let t = (row - edge.low.y) / (edge.high.y - edge.low.y);
                push_bounded(
                    &mut hits,
                    Crossing {
                        point: DVec2::new(edge.low.x + (edge.high.x - edge.low.x) * t, row),
                        edge: id,
                    },
                    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
                    "scribble crossings",
                )?;
            }
        }
        hits.sort_unstable_by(|a, b| a.point.x.total_cmp(&b.point.x).then(a.edge.cmp(&b.edge)));
        let reverse = index.rem_euclid(2) != 0;
        for pair_index in 0..hits.len() / 2 {
            work.tick()?;
            let pair_index = if reverse {
                hits.len() / 2 - pair_index - 1
            } else {
                pair_index
            };
            let [left_hit, right_hit] = [hits[2 * pair_index], hits[2 * pair_index + 1]];
            let [left, right] = [left_hit.point.x, right_hit.point.x];
            if right <= left {
                continue;
            }
            let inset = (right - left) * 0.25;
            let [left_inner, right_inner] = [left + inset, right - inset];
            let mut bow = band.min(inset);
            if bow > 0.0 {
                account_visits(&mut visits, active.len())?;
                for &id in &active {
                    work.tick()?;
                    bow = bow.min(0.8 * edges[id].distance_bound(left_inner, right_inner, row));
                    if bow == 0.0 {
                        break;
                    }
                }
            }
            let [start, inner_start, inner_end, end] = if reverse {
                [right, right_inner, left_inner, left]
            } else {
                [left, left_inner, right_inner, right]
            };
            let (start_hit, end_hit) = if reverse {
                (right_hit, left_hit)
            } else {
                (left_hit, right_hit)
            };
            if let Some((_, previous_hit)) =
                previous.filter(|(previous_index, _)| *previous_index == index - 1)
            {
                account_visits(&mut visits, MAX_TURN_EDGES)?;
                path.append_turn(&edges, previous_hit, start_hit, spacing * 4.0)?;
            }
            if bow == 0.0 {
                path.append_span(start, end, row, 0.0)?;
            } else {
                path.append_span(start, inner_start, row, 0.0)?;
                path.append_span(inner_start, inner_end, row, bow.copysign(signed_curvature))?;
                path.append_span(inner_end, end, row, 0.0)?;
            }
            previous = Some((index, end_hit));
        }
    }
    let lo = path.length * f64::from(controls.start_percent()) / 100.0;
    let hi = path.length * f64::from(controls.end_percent()) / 100.0;
    let mut out = Vec::new();
    for segment in path.segments {
        work.tick()?;
        let within = (
            (lo - segment.distance).max(0.0),
            (hi - segment.distance).min(segment.length),
        );
        if within.1 > within.0 {
            let sample = |d| unproject(segment.start.lerp(segment.end, d / segment.length));
            record_primitive(&mut out, sample(within.0), sample(within.1))?;
        }
    }
    Ok(out)
}

fn account_visits(visits: &mut usize, amount: usize) -> Result<(), MaskPathStrokeError> {
    *visits += amount;
    if *visits > MAX_EDGE_VISITS {
        return Err(MaskPathStrokeError::BudgetExceeded {
            resource: "scribble edge visits",
            limit: MAX_EDGE_VISITS,
        });
    }
    Ok(())
}

fn noise(seed: u32, row: i64, salt: u64) -> f64 {
    let mut bits =
        (row as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(seed) ^ (salt << 48);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    f64::from(((bits ^ (bits >> 31)) >> 40) as u32) * (2.0 / 16_777_216.0) - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectFrameExtent, StrokeGrade, StrokePaintStyle};
    use mondrian_core::ImageSampling;

    #[test]
    fn scribble_rejects_extreme_row_count_before_emitting_geometry() {
        let shape = MaskShape::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            corner_radius: 0.0,
        };
        let hatch = ScribbleHatch {
            angle: 0.0,
            spacing: SCRIBBLE_MIN_SIZE,
            spacing_variation: 0.0,
            curvature: 0.0,
            curvature_variation: 0.0,
            seed: 1,
        };
        let rejected = super::super::MaskPathStrokeLayout::prepare_with_hatch(
            &[shape],
            EffectFrameExtent::new(32, 50_000),
            ImageSampling::UNIT_SQUARE,
            StrokeGrade::new(StrokePaintStyle::OnOriginal, [1.0; 3], 2.0, 0.9, 1.0).unwrap(),
            MaskPathStrokeControls::default(),
            Some(hatch),
            &mut || Ok::<_, std::convert::Infallible>(()),
        );
        assert!(matches!(
            rejected,
            Err(ControlledMaskPathStrokeError::Layout(
                MaskPathStrokeError::BudgetExceeded { resource: "scribble rows", limit: MAX_ROWS }
            ))
        ));
    }
}
