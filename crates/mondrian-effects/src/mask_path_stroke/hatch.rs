//! Physical-grid hatch layout, shared by the scalar and device brush renderers.

use super::{
    flatten_shape, push_bounded, record_primitive, ControlledMaskPathStrokeError,
    MaskPathStrokeControls, MaskPathStrokeError, MaskPathStrokePrimitive, Work,
    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES, MASK_PATH_STROKE_MAX_PRIMITIVES,
};
use crate::mask::MaskShape;
use glam::DVec2;
use mondrian_core::mask_data::MaskOp;
use mondrian_core::TimelineTime;
use std::{
    hash::{Hash, Hasher},
    mem::size_of,
};

const MAX_ROWS: usize = MASK_PATH_STROKE_MAX_PRIMITIVES;
const MAX_EDGE_VISITS: usize = 8 * 1024 * 1024;
const CURVE_STEPS: usize = 4;
const MAX_TURN_EDGES: usize = 64;
mod boundary;
pub(crate) const SCRIBBLE_MIN_SIZE: f32 = 0.099_990_845;

pub(super) const EXTRA_PREPARE_BYTES: usize = 2
    * MASK_PATH_STROKE_MAX_FLATTENED_VERTICES
    * (size_of::<Edge>() + 2 * size_of::<usize>() + size_of::<Crossing>())
    + 2 * MASK_PATH_STROKE_MAX_PRIMITIVES * size_of::<Segment>()
    + 2 * super::MASK_PATH_STROKE_MAX_PATHS * size_of::<(super::FlatPath, f64)>();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FillArea {
    Interior,
    Centered,
    Inside,
    Outside,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EdgeCap {
    Round,
    Butt,
    Projecting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EdgeJoin {
    Round,
    Bevel,
    Miter,
}

/// Store only the resolved phase, so held samples share a graph identity.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Wiggle {
    epoch: i64,
    mix: f32,
}

impl Wiggle {
    pub(crate) const STILL: Self = Self { epoch: 0, mix: 0. };
    pub(crate) fn at(time: TimelineTime, rate: f32, smooth: bool) -> Self {
        // Scale before dividing so integer-rate boundaries (e.g. 29/100
        // at 100Hz) cannot jump one sample late through early rounding.
        let phase = time.numerator() as f64 * f64::from(rate) / time.denominator() as f64;
        let epoch = phase.floor();
        let t = (phase - epoch) as f32;
        Self {
            epoch: epoch as i64,
            mix: if smooth { t * t * (3.0 - 2.0 * t) } else { 0. },
        }
    }

    fn noise(self, seed: u32, row: i64, salt: u64) -> f64 {
        let sample = |epoch: i64| {
            let stream = salt ^ (epoch as u64).wrapping_mul(0xd1b5_4a32_d192_ed03);
            noise(seed, row, stream)
        };
        let a = sample(self.epoch);
        if self.mix == 0. {
            a
        } else {
            a + (sample(self.epoch.wrapping_add(1)) - a) * f64::from(self.mix)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScribbleHatch {
    pub(crate) fill: FillArea,
    pub(crate) edge_width: f32,
    pub(crate) cap: EdgeCap,
    pub(crate) join: EdgeJoin,
    pub(crate) miter_limit: f32,
    pub(crate) trim_path: bool,
    pub(crate) wiggle: Wiggle,
    /// Empty means draw each path independently, in authoring order.
    pub(crate) operations: Vec<MaskOp>,
    pub(crate) angle: f32,
    pub(crate) spacing: f32,
    pub(crate) spacing_variation: f32,
    pub(crate) curvature: f32,
    pub(crate) curvature_variation: f32,
    pub(crate) overlap: f32,
    pub(crate) overlap_variation: f32,
    pub(crate) seed: u32,
}

impl ScribbleHatch {
    pub(crate) fn hash_signature(&self, state: &mut impl Hasher) {
        self.fill.hash(state);
        self.edge_width.to_bits().hash(state);
        self.cap.hash(state);
        self.join.hash(state);
        self.miter_limit.to_bits().hash(state);
        self.trim_path.hash(state);
        self.wiggle.epoch.hash(state);
        self.wiggle.mix.to_bits().hash(state);
        self.operations.hash(state);
        [
            self.angle,
            self.spacing,
            self.spacing_variation,
            self.curvature,
            self.curvature_variation,
            self.overlap,
            self.overlap_variation,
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
    owner: u16,
    ring: u32,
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
    // Keep the geometric intersection intact for contour connectivity.
    shift: f64,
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
    rows: usize,
    visits: usize,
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
        if edges[from.edge].ring != edges[to.edge].ring {
            return Ok(());
        }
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
                if from.shift != 0.0 || to.shift != 0.0 {
                    // Topology and length were checked on the original contour.
                    // Interpolate the signed excursion at the intervening corners.
                    let dy = to.point.y - from.point.y;
                    if dy <= 0.0 {
                        break;
                    }
                    points[0].x += from.shift;
                    for p in &mut points[1..index] {
                        let t = (p.y - from.point.y) / dy;
                        p.x += from.shift + (to.shift - from.shift) * t;
                    }
                    points[index].x += to.shift;
                }
                for pair in points[..=index].windows(2) {
                    self.push(pair[0], pair[1])?;
                }
                break;
            }
            let first = edge.ring as usize;
            edge_id = if forward {
                if edges.get(edge_id + 1).is_some_and(|e| e.ring == edge.ring) {
                    edge_id + 1
                } else {
                    first
                }
            } else if edge_id == first {
                edges.partition_point(|e| e.ring <= edge.ring) - 1
            } else {
                edge_id - 1
            };
        }
        Ok(())
    }
}

pub(super) fn make_primitives<E>(
    shapes: &[MaskShape],
    extent: DVec2,
    controls: MaskPathStrokeControls,
    hatch: &ScribbleHatch,
    work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
) -> Result<Vec<MaskPathStrokePrimitive>, ControlledMaskPathStrokeError<E>> {
    if !hatch.angle.is_finite()
        || !(1.0..=1000.).contains(&hatch.edge_width)
        || !(1.0..=500.).contains(&hatch.miter_limit)
        || (!hatch.operations.is_empty() && hatch.operations.len() != shapes.len())
        || !(SCRIBBLE_MIN_SIZE..=200.0).contains(&hatch.spacing)
        || !(0.0..=200.0).contains(&hatch.spacing_variation)
        || !(0.0..=1.0).contains(&hatch.curvature)
        || !(0.0..=1.0).contains(&hatch.curvature_variation)
        || !(-1000.0..=1000.).contains(&hatch.overlap)
        || !(0.0..=1000.).contains(&hatch.overlap_variation)
        || !(1..=1000).contains(&hatch.seed)
    {
        return Err(MaskPathStrokeError::InvalidGeometry {
            reason: "invalid scribble layout controls",
        }
        .into());
    }
    let mut vertices = Vec::new();
    let mut path = HatchPath::default();
    let mut out = Vec::new();
    let mut begin = 0;
    let (sin, cos) = f64::from(hatch.angle).rem_euclid(360.0).to_radians().sin_cos();
    let along = DVec2::new(cos, sin);
    let across = DVec2::new(-sin, cos);
    let project = |p: DVec2| DVec2::new(p.dot(along), p.dot(across));
    let unproject = |p: DVec2| along * p.x + across * p.y;
    let mut contours = Vec::new();
    let mut total = 0.0;
    for shape in shapes {
        work.tick()?;
        let contour = flatten_shape(shape, extent, &mut vertices, work)?;
        if !contour.closed && hatch.fill != FillArea::Centered {
            return Err(MaskPathStrokeError::InvalidGeometry {
                reason: "only a centered edge accepts open paths",
            }
            .into());
        }
        let length = vertices[contour.start..contour.end].last().map_or(0., |v| v.distance);
        total += length;
        push_bounded(
            &mut contours,
            (contour, length),
            super::MASK_PATH_STROKE_MAX_PATHS,
            "scribble paths",
        )?;
    }
    let mut boundaries = boundary::Boundaries::default();
    let mut offset = 0.;
    let trim_path = hatch.trim_path && hatch.fill != FillArea::Interior;
    for (index, (contour, length)) in contours.into_iter().enumerate() {
        let points = &vertices[contour.start..contour.end];
        let owner = if hatch.operations.is_empty() {
            0
        } else {
            index as u16
        };
        if hatch.fill == FillArea::Interior {
            boundaries.add_interior(points, project, owner, work)?;
        } else {
            let (base, span) = if controls.sequential() {
                (offset, total)
            } else {
                (0., length)
            };
            let interval = if trim_path {
                let distance =
                    |percent| (span * (f64::from(percent) / 100.0) - base).clamp(0., length);
                (
                    distance(controls.start_percent()),
                    distance(controls.end_percent()),
                )
            } else {
                (0., length)
            };
            let stroke = boundary::Ribbon { points, interval, owner, closed: contour.closed };
            boundaries.add_ribbon(stroke, project, hatch, work)?;
        }
        offset += length;
        let last = index + 1 == shapes.len();
        if !hatch.operations.is_empty() && !last {
            continue;
        }
        scan(&boundaries.edges, hatch, &mut path, work)?;
        boundaries.edges.clear();
        if controls.sequential() && !last {
            continue;
        }
        // Restart the distance axis only after trimming the full sequence or
        // one independent contour. Keep the segment count global even when
        // trimming removes every primitive from an earlier contour.
        let (lo, hi) = if trim_path {
            (0., path.length)
        } else {
            (
                path.length * f64::from(controls.start_percent()) / 100.0,
                path.length * f64::from(controls.end_percent()) / 100.0,
            )
        };
        for segment in &path.segments[begin..] {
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
        begin = path.segments.len();
        path.length = 0.0;
    }
    Ok(out)
}

// Contour-local scan state prevents turns across disjoint masks. Row and
// edge visit budgets, like flattened vertices, cover the entire effect.
fn scan<E>(
    edges: &[Edge],
    hatch: &ScribbleHatch,
    path: &mut HatchPath,
    work: &mut Work<'_, impl FnMut() -> Result<(), E>>,
) -> Result<(), ControlledMaskPathStrokeError<E>> {
    if edges.is_empty() {
        return Ok(());
    }
    let mut order = Vec::new();
    order
        .try_reserve_exact(edges.len())
        .map_err(|_| MaskPathStrokeError::AllocationFailed { resource: "scribble edge order" })?;
    order.extend(0..edges.len());
    order.sort_unstable_by(|&a, &b| edges[a].low.y.total_cmp(&edges[b].low.y));
    let first = edges[order[0]];
    let spacing = f64::from(hatch.spacing);
    let jitter = f64::from(hatch.spacing_variation).min(spacing * 0.45);
    let first_row = ((first.low.y - jitter) / spacing - 0.5).ceil() as i64;
    let max_y = edges.iter().map(|edge| edge.high.y).fold(first.high.y, f64::max);
    let last_row = ((max_y + jitter) / spacing - 0.5).floor() as i64;
    path.rows += (last_row - first_row + 1).max(0) as usize;
    if path.rows > MAX_ROWS {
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
    let mut previous = None;
    for index in first_row..=last_row {
        work.tick()?;
        let rand = |salt| hatch.wiggle.noise(hatch.seed, index, salt);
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
        account_visits(&mut path.visits, active.len())?;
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
                        shift: 0.,
                    },
                    MASK_PATH_STROKE_MAX_FLATTENED_VERTICES,
                    "scribble crossings",
                )?;
            }
        }
        hits.sort_unstable_by(|a, b| a.point.x.total_cmp(&b.point.x).then(a.edge.cmp(&b.edge)));
        if !hatch.operations.is_empty() || hatch.fill != FillArea::Interior {
            boundary::visible_crossings(&mut hits, edges, hatch, &mut path.visits, work)?;
        }
        let reverse = index.rem_euclid(2) != 0;
        for pair_index in 0..hits.len() / 2 {
            work.tick()?;
            let pair_index = if reverse {
                hits.len() / 2 - pair_index - 1
            } else {
                pair_index
            };
            let [mut left_hit, mut right_hit] = [hits[2 * pair_index], hits[2 * pair_index + 1]];
            if right_hit.point.x <= left_hit.point.x {
                // A tangent or coincident crossing has no interior to extend.
                continue;
            }
            if hatch.overlap != 0.0 || hatch.overlap_variation != 0.0 {
                // Key the two endpoints by the original pair, before reversing the
                // scan order. Changing trim or traversal cannot reshuffle variation.
                let seed = hatch.seed ^ (pair_index as u32).wrapping_mul(0x9e37_79b9);
                let excursion = |salt| {
                    f64::from(hatch.overlap)
                        + hatch.wiggle.noise(seed, index, salt) * f64::from(hatch.overlap_variation)
                };
                left_hit.shift = -excursion(2);
                right_hit.shift = excursion(3);
            }
            let [left, right] = [
                left_hit.point.x + left_hit.shift,
                right_hit.point.x + right_hit.shift,
            ];
            if right <= left {
                continue;
            }
            let inset = (right - left) * 0.25;
            let [left_inner, right_inner] = [left + inset, right - inset];
            let mut bow = band.min(inset);
            if bow > 0.0 {
                account_visits(&mut path.visits, active.len())?;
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
            // Contours in a boolean stack can disappear between adjacent
            // scan lines. Following the original outline would paint through
            // a subtracted region, so do not add turns in that mode.
            if let Some((_, previous_hit)) = previous.filter(|(previous_index, _)| {
                hatch.operations.is_empty() && *previous_index == index - 1
            }) {
                account_visits(&mut path.visits, MAX_TURN_EDGES)?;
                path.append_turn(edges, previous_hit, start_hit, spacing * 4.0)?;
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
    Ok(())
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
        (row as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(seed) ^ salt.rotate_left(48);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    f64::from(((bits ^ (bits >> 31)) >> 40) as u32) * (2.0 / 16_777_216.0) - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectFrameExtent, StrokeGrade, StrokePaintStyle};
    use mondrian_core::ImageSampling;

    const STRAIGHT: ScribbleHatch = ScribbleHatch {
        fill: FillArea::Interior,
        edge_width: 20.,
        cap: EdgeCap::Round,
        join: EdgeJoin::Round,
        miter_limit: 4.,
        trim_path: false,
        wiggle: Wiggle::STILL,
        operations: Vec::new(),
        angle: 0.0,
        spacing: 8.0,
        spacing_variation: 0.0,
        curvature: 0.0,
        curvature_variation: 0.0,
        overlap: 0.,
        overlap_variation: 0.,
        seed: 1,
    };

    fn rect(x: f32, width: f32) -> MaskShape {
        MaskShape::Rectangle { x, y: 0.0, width, height: 1.0, corner_radius: 0.0 }
    }

    #[test]
    fn scribble_wiggle_interpolates_repeatable_epochs_across_zero() {
        let sample =
            |n, smooth| Wiggle::at(TimelineTime::new(n, 20).unwrap(), 10., smooth).noise(2, -3, 1);
        for n in [-2, 0] {
            let a = sample(n, false);
            let b = sample(n + 2, false);
            assert_ne!(a, b);
            assert_eq!(a, sample(n + 1, false));
            assert_eq!(a, sample(n, true));
            assert!((sample(n + 1, true) - (a + b) * 0.5).abs() < 1e-12);
        }
    }

    fn layout(
        shapes: &[MaskShape],
        hatch: ScribbleHatch,
        controls: MaskPathStrokeControls,
    ) -> crate::mask_path_stroke::MaskPathStrokeLayout {
        use crate::mask_path_stroke::MaskPathStrokeLayout;
        MaskPathStrokeLayout::prepare_with_hatch(
            shapes,
            EffectFrameExtent::new(64, 64),
            ImageSampling::UNIT_SQUARE,
            StrokeGrade::new(StrokePaintStyle::OnOriginal, [1.; 3], 1., 0.5, 1.).unwrap(),
            controls,
            Some(&ScribbleHatch { spacing: 1., ..hatch }),
            &mut || Ok::<_, ()>(()),
        )
        .unwrap()
    }

    #[test]
    fn scribble_directed_edges_and_miter_limit_respect_the_corner() {
        let shape = MaskShape::Rectangle {
            x: 0.25,
            y: 0.25,
            width: 0.5,
            height: 0.5,
            corner_radius: 0.,
        };
        let render = |fill, join, miter_limit| {
            layout(
                std::slice::from_ref(&shape),
                ScribbleHatch {
                    fill,
                    edge_width: 8.,
                    join,
                    miter_limit,
                    ..STRAIGHT
                },
                MaskPathStrokeControls::default(),
            )
        };
        for fill in [FillArea::Inside, FillArea::Right] {
            let inside = render(fill, EdgeJoin::Round, 4.);
            assert_eq!(inside.coverage_at_pixel(18, 32), 1.);
            assert_eq!(inside.coverage_at_pixel(13, 32), 0.);
            assert_eq!(inside.coverage_at_pixel(32, 32), 0.);
        }
        for fill in [FillArea::Outside, FillArea::Left] {
            let outside = render(fill, EdgeJoin::Round, 4.);
            assert_eq!(outside.coverage_at_pixel(18, 32), 0.);
            assert_eq!(outside.coverage_at_pixel(13, 32), 1.);
            assert_eq!(outside.coverage_at_pixel(9, 9), 0.);
            assert_eq!(outside.coverage_at_pixel(11, 11), 1.);
            assert_eq!(
                render(fill, EdgeJoin::Bevel, 4.).coverage_at_pixel(11, 11),
                0.
            );
            assert_eq!(
                render(fill, EdgeJoin::Miter, 4.).coverage_at_pixel(9, 9),
                1.
            );
            assert_eq!(
                render(fill, EdgeJoin::Miter, 1.).coverage_at_pixel(9, 9),
                0.
            );
        }
    }

    #[test]
    fn scribble_open_centered_edge_caps_and_path_trim_are_geometric() {
        use crate::mask::BezierPoint;
        let line = MaskShape::Path {
            points: [0.25, 0.75].map(|x| BezierPoint::new(glam::Vec2::new(x, 0.5))).to_vec(),
            closed: false,
        };
        let render = |cap, start, end| {
            layout(
                std::slice::from_ref(&line),
                ScribbleHatch {
                    fill: FillArea::Centered,
                    cap,
                    edge_width: 16.,
                    trim_path: true,
                    ..STRAIGHT
                },
                MaskPathStrokeControls::new(true, start, end, 0.).unwrap(),
            )
        };
        assert_eq!(
            render(EdgeCap::Butt, 0., 100.).coverage_at_pixel(10, 32),
            0.
        );
        let round = render(EdgeCap::Round, 0., 100.);
        assert_eq!(round.coverage_at_pixel(10, 32), 1.);
        assert_eq!(round.coverage_at_pixel(10, 25), 0.);
        assert_eq!(
            render(EdgeCap::Projecting, 0., 100.).coverage_at_pixel(10, 25),
            1.
        );
        let trimmed = render(EdgeCap::Butt, 25., 75.);
        assert_eq!(trimmed.coverage_at_pixel(21, 32), 0.);
        assert_eq!(trimmed.coverage_at_pixel(32, 32), 1.);
        assert_eq!(trimmed.coverage_at_pixel(42, 32), 0.);
    }

    #[test]
    fn scribble_combines_mask_modes_before_rasterization() {
        for (op, expected) in [
            (MaskOp::Add, [1., 1., 1.]),
            (MaskOp::Subtract, [1., 0., 0.]),
            (MaskOp::Intersect, [0., 1., 0.]),
            (MaskOp::Difference, [1., 0., 1.]),
        ] {
            let result = layout(
                &[rect(0.125, 0.5), rect(0.375, 0.5)],
                ScribbleHatch { operations: vec![MaskOp::Add, op], ..STRAIGHT },
                MaskPathStrokeControls::default(),
            );
            assert_eq!(
                [16, 32, 48].map(|x| result.coverage_at_pixel(x, 32)),
                expected
            );
        }
    }

    #[test]
    fn scribble_overlap_moves_both_endpoints_and_the_contour_turn() {
        let vertices = |overlap, overlap_variation, seed| {
            make_primitives(
                &[rect(0.25, 0.5)],
                DVec2::new(32., 16.),
                MaskPathStrokeControls::default(),
                &ScribbleHatch { overlap, overlap_variation, seed, ..STRAIGHT },
                &mut Work::new(&mut || Ok::<_, ()>(())),
            )
            .unwrap()
            .into_iter()
            .map(|p| p.endpoints)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            vertices(2., 0., 1),
            [[6., 4., 26., 4.], [26., 4., 26., 12.], [26., 12., 6., 12.]]
        );
        assert_eq!(
            vertices(-2., 0., 1),
            [
                [10., 4., 22., 4.],
                [22., 4., 22., 12.],
                [22., 12., 10., 12.]
            ]
        );
        assert!(vertices(-8., 0., 1).is_empty());
        assert!(vertices(-1000., 0., 1).is_empty());
        let positive = vertices(1000., 0., 1);
        assert_eq!(positive[0], [-992., 4., 1024., 4.]);
        let a = vertices(0., 5., 1);
        assert_eq!(a, vertices(0., 5., 1));
        assert_ne!(a, vertices(0., 5., 2));
        assert_eq!(a.len(), 3);
        assert_eq!(a[0][2], a[1][0]);
        assert_eq!(a[1][2], a[2][0]);
        assert!((a[0][0] - 8.).abs() <= 5. && (a[0][2] - 24.).abs() <= 5.);
        assert_ne!(a[0][0] - 8., 24. - a[0][2]);
    }

    #[test]
    fn scribble_unequal_runs_trim_physical_lengths_without_cross_mask_turns() {
        let shapes = [
            rect(0.0, 0.125),
            MaskShape::Path { points: vec![], closed: true },
            rect(0.25, 0.0),
            rect(0.5, 0.375),
        ];
        let trim = |sequential| {
            make_primitives(
                &shapes,
                DVec2::new(128.0, 8.0),
                MaskPathStrokeControls::new(sequential, 12.5, 62.5, 0.0).unwrap(),
                &STRAIGHT,
                &mut Work::new(&mut || Ok::<_, ()>(())),
            )
            .unwrap()
            .into_iter()
            .map(|p| p.endpoints)
            .collect::<Vec<_>>()
        };
        assert_eq!(trim(true), [[8., 4., 16., 4.], [64., 4., 88., 4.]]);
        assert_eq!(trim(false), [[2., 4., 10., 4.], [70., 4., 94., 4.]]);
    }

    #[test]
    fn scribble_rotated_retraced_contour_does_not_leave_dots() {
        let line = MaskShape::Ellipse {
            center: glam::Vec2::splat(0.5),
            radii: glam::Vec2::new(0.0, 0.45),
        };
        let shapes = [rect(0.1, 0.0), line, rect(0.5, 0.375)];
        let lay_out = |selection: &[MaskShape]| {
            make_primitives(
                selection,
                DVec2::new(128.0, 128.0),
                MaskPathStrokeControls::default(),
                &ScribbleHatch { angle: 31.0, ..STRAIGHT },
                &mut Work::new(&mut || Ok::<_, ()>(())),
            )
            .unwrap()
        };
        assert!(lay_out(&shapes[..2]).is_empty());
        assert_eq!(lay_out(&shapes), lay_out(&shapes[2..]));
    }

    #[test]
    fn scribble_scan_budgets_are_shared_across_contours() {
        let mut vertices = Vec::new();
        let mut checkpoint = || Ok::<_, ()>(());
        let mut work = Work::new(&mut checkpoint);
        flatten_shape(&rect(0.0, 1.0), DVec2::splat(8.), &mut vertices, &mut work).unwrap();
        let mut append = |path: &mut HatchPath| {
            let mut edges = boundary::Boundaries::default();
            edges.add_interior(&vertices, std::convert::identity, 0, &mut work)?;
            scan(&edges.edges, &STRAIGHT, path, &mut work)
        };
        let mut path = HatchPath { rows: MAX_ROWS - 1, ..Default::default() };
        append(&mut path).unwrap();
        assert_eq!(path.rows, MAX_ROWS);
        assert!(matches!(
            append(&mut path),
            Err(ControlledMaskPathStrokeError::Layout(
                MaskPathStrokeError::BudgetExceeded { resource: "scribble rows", .. }
            ))
        ));
        path.rows = 0;
        path.visits = MAX_EDGE_VISITS - path.visits;
        append(&mut path).unwrap();
        assert_eq!(path.visits, MAX_EDGE_VISITS);
        assert!(matches!(
            append(&mut path),
            Err(ControlledMaskPathStrokeError::Layout(
                MaskPathStrokeError::BudgetExceeded { resource: "scribble edge visits", .. }
            ))
        ));
    }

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
            overlap: 0.,
            overlap_variation: 0.,
            seed: 1,
            ..STRAIGHT
        };
        let rejected = super::super::MaskPathStrokeLayout::prepare_with_hatch(
            &[shape],
            EffectFrameExtent::new(32, 50_000),
            ImageSampling::UNIT_SQUARE,
            StrokeGrade::new(StrokePaintStyle::OnOriginal, [1.0; 3], 2.0, 0.9, 1.0).unwrap(),
            MaskPathStrokeControls::default(),
            Some(&hatch),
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
