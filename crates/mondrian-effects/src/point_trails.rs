//! Bounded point-track overlay on a straight, scene-linear full raster.
//! The immutable frame grade owns geometry only. Analysis and media
//! validation happen before rendering, never in the pixel loop.

use crate::{
    tracking::{trajectories::PointTracks, AnalysisSource},
    EffectFrameExtent, EffectRasterBounds,
};
use mondrian_core::{ImageSampling, TimelineTime};
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};
use thiserror::Error;

const HISTORY: usize = 24;
const TILE: u32 = 16;
const MAX_INDEX_BYTES: usize = 16 << 20;
const MAX_CANDIDATE_PIXELS: u64 = 1 << 28;

// Stable slots, independent of how many earlier observations have been lost.
const COLORS: [[f32; 3]; 10] = [
    [0., 0.85, 1.],
    [1., 0.62, 0.],
    [0.96, 0.08, 0.76],
    [0.36, 1., 0.12],
    [1., 0.14, 0.04],
    [0.44, 0.24, 1.],
    [0., 1., 0.50],
    [1., 0.95, 0.1],
    [0.26, 0.48, 1.],
    [1., 0.45, 0.58],
];

/// Failure before a track overlay can be rasterized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PointTrailsError {
    #[error("point trail smoothing radius must be at most 100 samples")]
    Smoothing,
    #[error("invalid point trail geometry or raster sampling")]
    Geometry,
    #[error("point trail frame length does not match the raster")]
    FrameLength,
    #[error("point trail work or storage exceeds the safe limit")]
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    start: [f64; 2],
    end: [f64; 2],
    slot: u8,
    age: u8, // zero is the current point
}

/// Immutable geometry at a single evaluated clip time.
#[derive(Debug, Clone, PartialEq)]
pub struct PointTrailsGrade {
    marks: Arc<[Mark]>,
    /// Camera display percentages. Absent for legacy point trails.
    camera_sizes: Option<[f32; 2]>,
    source: Option<AnalysisSource>,
    stage: Option<(EffectFrameExtent, EffectRasterBounds)>,
}

/// One shared rendering packet. Layout also consumed by point_trails.wgsl.
#[derive(Debug)]
pub struct PointTrailsPacket {
    /// Physical steps, line half-width, border, ring radius and tile grid.
    pub controls: [[f32; 4]; 2],
    /// Endpoints, unit direction / length / group, and straight RGBA.
    pub marks: Vec<[[f32; 4]; 3]>,
    /// Row-major tile masks in increasing paint order.
    pub tiles: Vec<u32>,
    /// Conservative number of candidate evaluations, including padded edges.
    pub candidate_pixels: u64,
}

impl PointTrailsGrade {
    /// No current observation means there is no visible overlay. Never
    /// extrapolate a point or bridge a missing observation.
    pub fn new(
        tracks: &PointTracks,
        time: TimelineTime,
        smoothing: u8,
    ) -> Result<Option<Self>, PointTrailsError> {
        if smoothing > 100 {
            return Err(PointTrailsError::Smoothing);
        }
        let rows = tracks.samples();
        let points = rows[0].observations.len();
        let stop = rows.partition_point(|row| row.time < time);
        let mut lines = Vec::with_capacity(points * (HISTORY.min(stop) + 1));
        let mut centers = Vec::with_capacity(points);
        for point in 0..points {
            let Some(current) = tracks.position_at(time, point, smoothing) else {
                continue;
            };
            let slot = point as u8;
            centers.push(Mark { start: current, end: current, slot, age: 0 });
            let mut end = current;
            for (age, frame) in (0..stop).rev().take(HISTORY).enumerate() {
                let Some(start) = tracks.smoothed_position(frame, point, smoothing) else {
                    break;
                };
                if start != end {
                    lines.push(Mark { start, end, slot, age: (age + 1) as u8 });
                }
                end = start;
            }
        }
        if centers.is_empty() {
            return Ok(None);
        }
        lines.extend(centers);
        if lines.iter().flat_map(|m| [m.start, m.end]).flatten().any(|v| !v.is_finite()) {
            return Err(PointTrailsError::Geometry);
        }
        Ok(Some(Self {
            marks: lines.into(),
            camera_sizes: None,
            source: None,
            stage: None,
        }))
    }

    /// Emit one independently scaled crosshair plus the visible markers of
    /// an observed camera. Both paths share packed primitives and budgets.
    pub fn camera(
        analysis: &crate::tracking::camera::CameraAnalysis,
        index: usize,
        projected: bool,
        sizes: [f32; 2],
    ) -> Result<Option<Self>, PointTrailsError> {
        if sizes.iter().any(|v| !(0.0..=10000.).contains(v)) {
            return Err(PointTrailsError::Geometry);
        }
        let mut marks = Vec::new();
        if sizes[0] > 0. {
            let rows = analysis.markers(index).ok_or(PointTrailsError::Geometry)?;
            for item in rows {
                let p = if projected {
                    item.projected
                } else {
                    item.measured
                };
                marks.push(Mark {
                    start: p,
                    end: p,
                    slot: item.slot % COLORS.len() as u8,
                    age: 0,
                });
            }
        }
        if sizes[1] > 0.
            && let Some(p) = analysis.target(index)
            && p.iter().all(|v| (0.0..=1.).contains(v))
        {
            for axis in 0..2 {
                marks.push(Mark { start: p, end: p, slot: axis, age: 1 });
            }
        }
        if marks.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            marks: marks.into(),
            camera_sizes: Some(sizes),
            source: None,
            stage: None,
        }))
    }

    /// Attach evidence for preview/export validation. It cannot affect pixels.
    pub fn with_source(mut self, source: AnalysisSource) -> Self {
        self.source = Some(source);
        self
    }

    pub fn source(&self) -> Option<AnalysisSource> {
        self.source
    }

    /// Keep coordinates on the original layer when an upstream pass adds
    /// a border. A half-pixel shift is significant for odd grid changes.
    pub fn with_stage(&self, original: EffectFrameExtent, stage: EffectRasterBounds) -> Self {
        let mut grade = self.clone();
        grade.stage = Some((original, stage));
        grade
    }

    pub fn hash_state(&self, state: &mut impl Hasher) {
        self.stage.hash(state);
        if let Some(sizes) = self.camera_sizes {
            b"camera".hash(state);
            sizes.map(|v| if v == 0. { 0 } else { v.to_bits() }).hash(state);
        }
        self.marks.len().hash(state);
        for mark in self.marks.iter() {
            for x in mark.start.into_iter().chain(mark.end) {
                (if x == 0. { 0 } else { x.to_bits() }).hash(state);
            }
            mark.slot.hash(state);
            mark.age.hash(state);
        }
    }

    pub fn retained_bytes(&self) -> usize {
        size_of_val(self.marks.as_ref())
    }

    pub fn estimated_cost(&self) -> u32 {
        8 + 2 * self.marks.len() as u32
    }

    fn words(&self) -> usize {
        self.marks.len().div_ceil(32)
    }

    fn index_words(&self, extent: EffectFrameExtent) -> Option<usize> {
        let nx = extent.width().div_ceil(TILE) as usize;
        let ny = extent.height().div_ceil(TILE) as usize;
        nx.checked_mul(ny)?
            .checked_mul(self.words())
            .filter(|words| *words <= MAX_INDEX_BYTES / 4)
    }

    /// Heap storage for one draw, excluding caller-owned input and output.
    pub fn scratch_bytes(&self, extent: EffectFrameExtent) -> Option<usize> {
        Some(self.index_words(extent)? * 4 + self.marks.len() * size_of::<[[f32; 4]; 3]>())
    }

    /// Reproject into the actual sample grid once, before recording device work.
    pub fn packet(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
    ) -> Result<PointTrailsPacket, PointTrailsError> {
        self.prepare(extent, sampling, &mut || Ok(()))
    }

    fn prepare<E: From<PointTrailsError>>(
        &self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<PointTrailsPacket, E> {
        checkpoint()?;
        let count = self.index_words(extent).ok_or(PointTrailsError::Budget)?;
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let step = [sampling.sample_aspect_ratio().to_f64() / sx, sy.recip()];
        let density = step[0].max(step[1]).recip();
        let [dx, dy] = step.map(|v| (v * density) as f32);
        let width = extent.width();
        let height = extent.height();
        if extent.is_empty() || width.max(height) > 1 << 20 || dx.min(dy) < 1e-6 || density > 1e6 {
            return Err(PointTrailsError::Geometry.into());
        }
        let unit = density as f32;
        let radius = (5. * unit).max(3.) * self.camera_sizes.map_or(1., |s| s[0] * 0.01);
        let stroke = (0.9 * unit).max(0.8);
        let border = (0.85 * unit).max(1.);
        let nx = width.div_ceil(TILE);
        let mut packet = PointTrailsPacket {
            controls: [
                [dx, dy, stroke, border],
                [radius, nx as f32, self.words() as f32, TILE as f32],
            ],
            marks: Vec::with_capacity(self.marks.len()),
            tiles: vec![0; count],
            candidate_pixels: 0,
        };
        let (original, stage) =
            self.stage.unwrap_or((extent, EffectRasterBounds::from_extent(extent)));
        if original.is_empty() || stage.extent() != extent {
            return Err(PointTrailsError::Geometry.into());
        }
        let [ox, oy] = stage.origin_half_pixels().map(|x| x as f64 * 0.5);
        let project = |[x, y]: [f64; 2]| -> Result<_, PointTrailsError> {
            let p = [
                ((x * f64::from(original.width()) - ox) * f64::from(dx)) as f32,
                ((y * f64::from(original.height()) - oy) * f64::from(dy)) as f32,
            ];
            if p.iter().all(|v| v.abs() <= 4_194_304.) {
                Ok(p)
            } else {
                Err(PointTrailsError::Geometry)
            }
        };
        for (index, mark) in self.marks.iter().enumerate() {
            checkpoint()?;
            let mut from = project(mark.start)?;
            let mut to = project(mark.end)?;
            if mark.age != 0
                && let Some(sizes) = self.camera_sizes
            {
                let arm = (12. * unit).max(6.) * (sizes[1] * 0.01);
                from[usize::from(mark.slot)] -= arm;
                to[usize::from(mark.slot)] += arm;
            }
            let [x0, y0] = from;
            let [x1, y1] = to;
            let (vx, vy) = (x1 - x0, y1 - y0);
            let length = vx.hypot(vy);
            let (ux, uy) = if length > 0. {
                (vx / length, vy / length)
            } else {
                (0., 0.)
            };
            let marker = mark.age == 0;
            let group = usize::from(mark.slot) + if marker { COLORS.len() } else { 0 };
            let alpha = if marker {
                1.
            } else {
                0.92 * (HISTORY + 1 - usize::from(mark.age)) as f32 / HISTORY as f32
            };
            let [r, g, b] = COLORS[usize::from(mark.slot)];
            packet.marks.push([
                [x0, y0, x1, y1],
                [ux, uy, length, group as f32],
                [r, g, b, alpha],
            ]);
            packet.index(index, height.div_ceil(TILE))?;
        }
        Ok(packet)
    }
}

impl PointTrailsPacket {
    // Clip each segment against the tile row dilated by the stroke radius,
    // then dilate its horizontal projection. This is conservative even for
    // near-horizontal strokes, without scanning a diagonal's entire box.
    fn index(&mut self, index: usize, ny: u32) -> Result<(), PointTrailsError> {
        let [[dx, dy, stroke, border], [radius, nx, words, _]] = self.controls;
        let [[x0, y0, x1, y1], [_, _, _, group], _] = self.marks[index];
        let marker = group >= COLORS.len() as f32;
        let magnitude = [x0, y0, x1, y1].into_iter().map(f32::abs).fold(1., f32::max);
        let support = f64::from(
            stroke
                + border
                + 1.
                + 16. * f32::EPSILON * magnitude
                + if marker { radius } else { 0. },
        );
        let [x0, y0, x1, y1] = [x0, y0, x1, y1].map(f64::from);
        let tw = f64::from(dx) * f64::from(TILE);
        let th = f64::from(dy) * f64::from(TILE);
        let first = ((y0.min(y1) - support) / th).floor() as u32;
        let end = (((y0.max(y1) + support) / th).ceil() as u32).min(ny);
        let (nx, words) = (nx as usize, words as usize);
        for ty in first..end {
            let (left, right) = if y1 == y0 {
                (x0, x1)
            } else {
                let x = |y| x0 + (x1 - x0) * f64::clamp((y - y0) / (y1 - y0), 0., 1.);
                (
                    x(f64::from(ty) * th - support),
                    x(f64::from(ty + 1) * th + support),
                )
            };
            let start = ((left.min(right) - support) / tw).floor() as usize;
            let stop = (((left.max(right) + support) / tw).ceil() as usize).min(nx);
            self.candidate_pixels += stop.saturating_sub(start) as u64 * u64::from(TILE * TILE);
            if self.candidate_pixels > MAX_CANDIDATE_PIXELS {
                return Err(PointTrailsError::Budget);
            }
            for tx in start..stop {
                self.tiles[(ty as usize * nx + tx) * words + index / 32] |= 1 << (index % 32);
            }
        }
        Ok(())
    }

    fn paint(&self, p: [f32; 2], tile: &[u32], base: [f32; 4]) -> [f32; 4] {
        let [[_, _, stroke, border], [radius, _, _, _]] = self.controls;
        let mut layers = [0.; 4];
        let mut ink = [0.; 4];
        let mut group = -1.;
        // Within one polyline use the union of the covered areas, so
        // overlapping end caps never introduce a dark seam at a join.
        for (wi, &word) in tile.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let index = 32 * wi + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let [[x0, y0, x1, y1], [ux, uy, len, id], [r, g, b, a]] = self.marks[index];
                let (x, y) = (p[0] - x0, p[1] - y0);
                let t = x * ux + y * uy;
                let square = if t <= 0. {
                    x * x + y * y
                } else if t >= len {
                    let (x, y) = (p[0] - x1, p[1] - y1);
                    x * x + y * y
                } else {
                    let cross = x * uy - y * ux;
                    cross * cross
                };
                let d = square.sqrt();
                let distance = if id >= COLORS.len() as f32 {
                    (d - radius).abs().min(d - 0.4 * stroke)
                } else {
                    d
                };
                let coverage = stroke + 0.5 - distance;
                let outline = (coverage + border).clamp(0., 1.) * a;
                if outline <= 0. {
                    continue;
                }
                if id != group {
                    layers = over(ink, layers);
                    ink = [0.; 4];
                    group = id;
                }
                let color = coverage.clamp(0., 1.) * a;
                for (c, v) in ink.iter_mut().zip([r * color, g * color, b * color, outline]) {
                    *c = c.max(v);
                }
            }
        }
        let paint = over(ink, layers);
        if paint[3] <= 0. {
            return base;
        }
        let remain = base[3].clamp(0., 1.) * (1. - paint[3]);
        let alpha = paint[3] + remain;
        let color = |i: usize| (paint[i] + base[i] * remain) / alpha;
        [color(0), color(1), color(2), alpha]
    }
}

fn over(foreground: [f32; 4], background: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| foreground[i] + background[i] * (1. - foreground[3]))
}

/// Render one complete straight-coverage frame in place.
pub fn point_trails_frame_f32(
    frame: &mut [[f32; 4]],
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    grade: &PointTrailsGrade,
) -> Result<(), PointTrailsError> {
    apply_point_trails_controlled(frame, extent, sampling, grade, &mut || Ok(()))
}

pub(crate) fn apply_point_trails_controlled<E: From<PointTrailsError>>(
    frame: &mut [[f32; 4]],
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    grade: &PointTrailsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    if (extent.width() as usize).checked_mul(extent.height() as usize) != Some(frame.len()) {
        return Err(PointTrailsError::FrameLength.into());
    }
    if frame.is_empty() {
        return checkpoint();
    }
    let packet = grade.prepare(extent, sampling, checkpoint)?;
    let [[dx, dy, _, _], [_, nx, words, _]] = packet.controls;
    let (nx, words) = (nx as usize, words as usize);
    for (y, row) in frame.chunks_exact_mut(extent.width() as usize).enumerate() {
        checkpoint()?;
        for (tx, chunk) in row.chunks_mut(TILE as usize).enumerate() {
            let start = (y / TILE as usize * nx + tx) * words;
            let tile = &packet.tiles[start..start + words];
            if tile.iter().all(|word| *word == 0) {
                continue;
            }
            for (offset, pixel) in chunk.iter_mut().enumerate() {
                let x = tx * TILE as usize + offset;
                let p = [(x as f32 + 0.5) * dx, (y as f32 + 0.5) * dy];
                *pixel = packet.paint(p, tile, *pixel);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracking::{
        trajectories::{PointSample, PointSeeds, TrackRequest},
        PointLoss, PointMatch, PointTrackingSettings,
    };
    use mondrian_core::{Rational, SampleAspectRatio};

    fn time(t: i64) -> TimelineTime {
        TimelineTime::new(t, 24).unwrap()
    }

    fn tracks(rows: Vec<Vec<Option<[f32; 2]>>>) -> PointTracks {
        let request = TrackRequest {
            reference: 0,
            seeds: PointSeeds::Automatic(rows[0].len() as u8),
            matching: PointTrackingSettings::default(),
        };
        let samples = rows
            .into_iter()
            .enumerate()
            .map(|(i, positions)| PointSample {
                time: time(i as i64 * 2),
                observations: positions
                    .into_iter()
                    .map(|position| match position {
                        Some(position) => PointMatch::Tracked {
                            position,
                            confidence: 1.,
                            round_trip_error_px: 0.,
                        },
                        None => PointMatch::Lost(PointLoss::Occluded),
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        serde_json::from_value(
            serde_json::json!({"request": request, "raster":[128,64], "samples": samples}),
        )
        .unwrap()
    }

    fn still() -> PointTrailsGrade {
        PointTrailsGrade::new(&tracks(vec![vec![Some([0.25, 0.25])]]), time(0), 0)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn missing_endpoint_breaks_only_its_own_slot_and_never_extrapolates() {
        let tracks = tracks(vec![
            vec![Some([0.1, 0.2]), Some([0.25, 0.5])],
            vec![None, Some([0.75, 0.5])],
            vec![None, None],
        ]);
        let g = PointTrailsGrade::new(&tracks, time(1), 0).unwrap().unwrap();
        assert_eq!(g.marks.len(), 2);
        assert_eq!(g.marks[0].start, [0.25, 0.5]);
        assert_eq!(g.marks[0].end, [0.5, 0.5]);
        assert_eq!(g.marks[1].slot, 1);
        assert_eq!(g.marks[1].start, [0.5, 0.5]);
        for t in [-1, 3, 4, 5] {
            assert_eq!(PointTrailsGrade::new(&tracks, time(t), 100).unwrap(), None);
        }
        assert_eq!(
            PointTrailsGrade::new(&tracks, time(0), 101),
            Err(PointTrailsError::Smoothing)
        );
    }

    #[test]
    fn smoothing_and_stationary_points_preserve_the_observed_center() {
        let sequence = tracks(vec![
            vec![Some([0.25, 0.25])],
            vec![Some([0.25, 0.25])],
            vec![Some([0.75, 0.5])],
        ]);
        let stationary = PointTrailsGrade::new(&sequence, time(2), 0).unwrap().unwrap();
        assert_eq!(stationary, still());
        let smooth = PointTrailsGrade::new(&sequence, time(2), 2).unwrap().unwrap();
        assert_eq!(
            smooth.marks.last().unwrap().start,
            sequence.smoothed_position(1, 0, 2).unwrap()
        );
        assert_ne!(smooth, stationary);
    }

    #[test]
    fn magnify_one_sided_growth_preserves_point_trails_layer_positions() {
        use crate::{
            EffectColorDomain, EffectFloatFrameView, EffectGraphBuilderState, EffectRenderOp,
            EffectValueFormat, EffectWorkingPrecision, MagnifyGrade, MagnifyScaling, MagnifyShape,
        };
        let original = EffectFrameExtent::new(32, 32);
        let lens = MagnifyGrade::new(
            [1., 16.],
            18.,
            5.,
            0.,
            1.,
            MagnifyShape::Square,
            MagnifyScaling::Bilinear,
            mondrian_core::BlendMode::Normal,
        )
        .unwrap()
        .with_layer_resize(1.)
        .unwrap();
        let mut builder = EffectGraphBuilderState::new();
        builder.append_unary(EffectRenderOp::Magnify { grade: lens });
        builder.append_unary(EffectRenderOp::PointTrails { grade: std::sync::Arc::new(still()) });
        let graph = crate::compile_reference_render_graph(builder.finish()).unwrap();
        let bounds = graph.output_raster_bounds(original).unwrap();
        assert_eq!(bounds.origin(), [-7, 0]);
        let pixels = vec![[0.; 4]; 32 * 32];
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let actual = crate::apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(original, format, ImageSampling::UNIT_SQUARE, &pixels),
            &graph,
            0,
        )
        .unwrap();
        let mut expected = vec![[0.; 4]; 39 * 32];
        point_trails_frame_f32(
            &mut expected,
            bounds.extent(),
            ImageSampling::UNIT_SQUARE,
            &still().with_stage(original, bounds),
        )
        .unwrap();
        assert!(expected.iter().any(|p| p[3] == 1.));
        assert_eq!(actual.pixels(), expected);
    }

    #[test]
    fn painted_pixels_have_straight_coverage_and_hidden_neighbors_are_identical() {
        let original = EffectFrameExtent::new(32, 32);
        let extent = EffectFrameExtent::new(39, 39);
        let stage = EffectRasterBounds::centered_on(original, extent).unwrap();
        let grade = still().with_stage(original, stage);
        let base = [3., -0.25, 0.5, 0.];
        let mut frame = vec![base; 39 * 39];
        point_trails_frame_f32(&mut frame, extent, ImageSampling::UNIT_SQUARE, &grade).unwrap();
        assert_eq!(frame[11 * 39 + 11], [0., 0.85, 1., 1.]);
        assert_eq!(frame[0], base);
        assert!(frame.iter().any(|p| p[3] > 0. && p[3] < 1.));
        let sampling = ImageSampling::new(
            SampleAspectRatio::new(2, 1).unwrap(),
            [Rational::new(1, 1); 2],
        )
        .unwrap();
        frame.fill(base);
        point_trails_frame_f32(&mut frame, extent, sampling, &grade).unwrap();
        assert_eq!(frame[11 * 39 + 14], frame[17 * 39 + 11]);
        assert!((frame[11 * 39 + 16][3] - 0.3).abs() < 1e-6);
        assert_eq!(frame[11 * 39 + 17], base);
        assert!(frame[17 * 39 + 11][3] > 0.9);
        assert!(matches!(
            grade.packet(original, sampling),
            Err(PointTrailsError::Geometry)
        ));
    }

    #[test]
    fn clipped_tile_index_matches_unpruned_capsules_across_multiple_words() {
        let rows = (0..18)
            .map(|i| {
                vec![
                    Some([i as f32 / 17., (i * 9 % 17) as f32 / 17.]),
                    Some([0.5, i as f32 / 17.]),
                    Some([i as f32 / 17., 0.75]),
                ]
            })
            .collect();
        let grade = PointTrailsGrade::new(&tracks(rows), time(34), 0).unwrap().unwrap();
        let sampling = ImageSampling::new(
            SampleAspectRatio::new(4, 3).unwrap(),
            [Rational::new(1, 2), Rational::new(3, 4)],
        )
        .unwrap();
        let extent = EffectFrameExtent::new(129, 73);
        let data = grade.packet(extent, sampling).unwrap();
        assert_eq!(grade.words(), 2);
        let [[dx, dy, _, _], _] = data.controls;
        let all = [u32::MAX, (1 << (data.marks.len() - 32)) - 1];
        let base = [2.25, -1.5, 0.3, 1e-7];
        let mut frame = vec![base; 129 * 73];
        point_trails_frame_f32(&mut frame, extent, sampling, &grade).unwrap();
        for (i, pixel) in frame.iter().enumerate() {
            let p = [((i % 129) as f32 + 0.5) * dx, ((i / 129) as f32 + 0.5) * dy];
            assert_eq!(*pixel, data.paint(p, &all, base));
        }
    }

    #[test]
    fn bounded_history_and_work_admission_are_checked_before_drawing() {
        let rows = (0..38)
            .map(|i| (0..10).map(|j| Some([(i % 2) as f32, j as f32 / 10.])).collect())
            .collect();
        let grade = PointTrailsGrade::new(&tracks(rows), time(74), 0).unwrap().unwrap();
        assert_eq!(grade.marks.len(), 250);
        let dci = EffectFrameExtent::new(4096, 2160);
        assert_eq!(grade.scratch_bytes(dci), Some(1_117_920));
        let huge =
            ImageSampling::new(SampleAspectRatio::SQUARE, [Rational::new(4096, 1); 2]).unwrap();
        assert!(matches!(
            grade.packet(dci, huge),
            Err(PointTrailsError::Budget)
        ));
        assert_eq!(
            grade.scratch_bytes(EffectFrameExtent::new(u32::MAX, u32::MAX)),
            None
        );
        let mut pixels = [[0.; 4]; 16];
        let extent = EffectFrameExtent::new(4, 4);
        assert_eq!(
            point_trails_frame_f32(
                &mut pixels[..15],
                extent,
                ImageSampling::UNIT_SQUARE,
                &grade
            ),
            Err(PointTrailsError::FrameLength)
        );
        let mut seen = 0;
        let cancel = apply_point_trails_controlled(
            &mut pixels,
            extent,
            ImageSampling::UNIT_SQUARE,
            &grade,
            &mut || {
                seen += 1;
                if seen == 5 {
                    Err(PointTrailsError::Budget)
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(seen, 5);
        assert_eq!(cancel, Err(PointTrailsError::Budget));
        assert_eq!(pixels, [[0.; 4]; 16]);
    }
}
