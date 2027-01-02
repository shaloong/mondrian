//! Motion tile: repeats the incoming frame over a tiled field.
//!
//! The tile is the source frame scaled by the authored tile width and tile
//! height percentages, anchored at the authored tile centre. The tiled field
//! itself is scaled by the authored output width and height percentages, so a
//! value above 100 % pushes the tiling pattern beyond the frame. `mirror
//! edges` flips every other tile along each axis, `phase` shifts the tiling
//! origin by whole pixels and the horizontal phase shifts it by a fraction of
//! a tile. Tiles never sample outside the source frame: the resolved source
//! coordinate is clamped, which keeps the edge pixel replicated and avoids
//! inventing colour.
//!
//! Both renderers use the same separable source index calculation. The
//! fragment pass fetches a single texel from the resolved column and row.

use thiserror::Error;

/// Smallest accepted tile size in source pixels per axis.
const MIN_TILE_PIXELS: f32 = 1.0;

/// Largest accepted tile or output extent as an authored percentage.
pub const MOTION_TILE_MAX_PERCENT: f32 = 30_000.0;

/// Errors produced when the authored parameter set is not usable.
#[derive(Debug, Error, PartialEq)]
pub enum MotionTileError {
    #[error(
        "motion tile tile width must be finite and within [0, {MOTION_TILE_MAX_PERCENT}] percent"
    )]
    TileWidth,
    #[error(
        "motion tile tile height must be finite and within [0, {MOTION_TILE_MAX_PERCENT}] percent"
    )]
    TileHeight,
    #[error(
        "motion tile output width must be finite and within [0, {MOTION_TILE_MAX_PERCENT}] percent"
    )]
    OutputWidth,
    #[error("motion tile output height must be finite and within [0, {MOTION_TILE_MAX_PERCENT}] percent")]
    OutputHeight,
    #[error("motion tile centre must be finite")]
    Center,
    #[error("motion tile phase must be finite")]
    Phase,
    #[error("motion tile horizontal phase must be finite and within [0, 1]")]
    HorizontalPhase,
}

/// Authored motion tile parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionTileGrade {
    center: [f32; 2],
    tile_width_percent: f32,
    tile_height_percent: f32,
    output_width_percent: f32,
    output_height_percent: f32,
    mirror_edges: bool,
    phase: f32,
    horizontal_phase: f32,
}

impl MotionTileGrade {
    /// Builds a grade, rejecting values that cannot define a tile field.
    pub fn new(
        center: [f32; 2],
        tile_width_percent: f32,
        tile_height_percent: f32,
        output_width_percent: f32,
        output_height_percent: f32,
        mirror_edges: bool,
        phase: f32,
        horizontal_phase: f32,
    ) -> Result<Self, MotionTileError> {
        if !center[0].is_finite() || !center[1].is_finite() {
            return Err(MotionTileError::Center);
        }
        for (value, error) in [
            (tile_width_percent, MotionTileError::TileWidth),
            (tile_height_percent, MotionTileError::TileHeight),
            (output_width_percent, MotionTileError::OutputWidth),
            (output_height_percent, MotionTileError::OutputHeight),
        ] {
            if !value.is_finite() || !(0.0..=MOTION_TILE_MAX_PERCENT).contains(&value) {
                return Err(error);
            }
        }
        if !phase.is_finite() {
            return Err(MotionTileError::Phase);
        }
        if !horizontal_phase.is_finite() || !(0.0..=1.0).contains(&horizontal_phase) {
            return Err(MotionTileError::HorizontalPhase);
        }
        Ok(Self {
            center,
            tile_width_percent,
            tile_height_percent,
            output_width_percent,
            output_height_percent,
            mirror_edges,
            phase,
            horizontal_phase,
        })
    }

    /// Tile centre in frame pixels.
    pub fn center(&self) -> [f32; 2] {
        self.center
    }

    /// Tile width as a percentage of the frame width.
    pub fn tile_width_percent(&self) -> f32 {
        self.tile_width_percent
    }

    /// Tile height as a percentage of the frame height.
    pub fn tile_height_percent(&self) -> f32 {
        self.tile_height_percent
    }

    /// Output field width as a percentage of the frame width.
    pub fn output_width_percent(&self) -> f32 {
        self.output_width_percent
    }

    /// Output field height as a percentage of the frame height.
    pub fn output_height_percent(&self) -> f32 {
        self.output_height_percent
    }

    /// Whether alternating tiles are mirrored.
    pub fn mirror_edges(&self) -> bool {
        self.mirror_edges
    }

    /// Whole-pixel phase offset applied to both axes.
    pub fn phase(&self) -> f32 {
        self.phase
    }

    /// Fraction of a tile added to the horizontal phase.
    pub fn horizontal_phase(&self) -> f32 {
        self.horizontal_phase
    }

    /// Whether the tile field has unit geometry and no phase or mirroring.
    /// This is an identity only when the centre is also the frame centre.
    pub fn is_identity(&self) -> bool {
        !self.mirror_edges
            && self.phase == 0.0
            && self.horizontal_phase == 0.0
            && (self.tile_width_percent - 100.0).abs() <= f32::EPSILON
            && (self.tile_height_percent - 100.0).abs() <= f32::EPSILON
            && (self.output_width_percent - 100.0).abs() <= f32::EPSILON
            && (self.output_height_percent - 100.0).abs() <= f32::EPSILON
    }

    /// Resolved geometry for callers inspecting the original eight controls.
    /// Mirroring is separate. Rendering uses the resolved source indices.
    pub fn gpu_controls(&self, width: u32, height: u32) -> [f32; 8] {
        let (tile_width, tile_height) = self.tile_pixels(width, height);
        let (output_width, output_height) = self.output_pixels(width, height);
        [
            tile_width,
            tile_height,
            output_width,
            output_height,
            self.center[0],
            self.center[1],
            self.phase,
            self.horizontal_phase * tile_width,
        ]
    }

    fn tile_pixels(&self, width: u32, height: u32) -> (f32, f32) {
        let tile_width =
            (width.max(1) as f32 * self.tile_width_percent / 100.0).max(MIN_TILE_PIXELS);
        let tile_height =
            (height.max(1) as f32 * self.tile_height_percent / 100.0).max(MIN_TILE_PIXELS);
        (tile_width, tile_height)
    }

    fn output_pixels(&self, width: u32, height: u32) -> (f32, f32) {
        let output_width =
            (width.max(1) as f32 * self.output_width_percent / 100.0).max(MIN_TILE_PIXELS);
        let output_height =
            (height.max(1) as f32 * self.output_height_percent / 100.0).max(MIN_TILE_PIXELS);
        (output_width, output_height)
    }

    fn axes(&self, width: u32, height: u32) -> [TileAxis; 2] {
        let (w, h) = self.tile_pixels(width, height);
        let output = [self.output_width_percent, self.output_height_percent];
        [0, 1].map(|i| {
            let tile = [w, h][i];
            TileAxis {
                length: [width, height][i].max(1),
                center: self.center[i],
                period: tile * (output[i] / 100.).max(0.01),
                phase: self.phase / tile,
                shift: if i == 0 { self.horizontal_phase } else { 0. },
                mirror: self.mirror_edges,
            }
        })
    }

    /// Source columns followed by source rows. Resolve nearest-neighbour
    /// decisions once on the host so a GPU cannot round across a tile seam.
    pub fn source_indices(&self, width: u32, height: u32) -> impl Iterator<Item = u32> {
        let [horizontal, vertical] = self.axes(width, height);
        (0..width)
            .map(move |x| horizontal.index(x))
            .chain((0..height).map(move |y| vertical.index(y)))
    }

    /// Resolves the source coordinate for one destination pixel.
    pub fn source_pixel(&self, x: u32, y: u32, width: u32, height: u32) -> (usize, usize) {
        let [horizontal, vertical] = self.axes(width, height);
        (horizontal.index(x) as usize, vertical.index(y) as usize)
    }
}

struct TileAxis {
    length: u32,
    center: f32,
    period: f32,
    phase: f32,
    shift: f32,
    mirror: bool,
}

impl TileAxis {
    fn index(&self, i: u32) -> u32 {
        // Preserve the original evaluation order at fractional tile boundaries.
        let q = (i as f32 + 0.5 - self.center) / self.period + 0.5 - self.phase - self.shift;
        let tile = q.floor();
        let mut fraction = q - tile;
        if self.mirror && (tile as i64).rem_euclid(2) == 1 {
            fraction = 1.0 - fraction;
        }
        ((fraction * self.length as f32) as u32).min(self.length - 1)
    }
}

/// Applies motion tile in place; the source frame is snapshotted first so the
/// remap never reads pixels it has already written.
pub(crate) fn apply_motion_tile_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &MotionTileGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Ok(false);
    }
    let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
        return Ok(false);
    };
    checkpoint()?;
    if grade.is_identity() && grade.center == [w as f32 * 0.5, h as f32 * 0.5] {
        return Ok(true);
    }
    const INTERVAL: usize = 65_536;
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(INTERVAL) {
        source.extend_from_slice(chunk);
        checkpoint()?;
    }

    // Reuse the horizontal mapping across rows without a second heap allocation.
    let [horizontal, vertical] = grade.axes(w, h);
    let mut columns = [0_u32; 1024];
    let mut written = 0;
    for start in (0..width).step_by(columns.len()) {
        let count = (width - start).min(columns.len());
        let indices = &mut columns[..count];
        for (i, index) in indices.iter_mut().enumerate() {
            *index = horizontal.index((start + i) as u32);
        }
        for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
            let base = vertical.index(y as u32) as usize * width;
            let input = &source[base..base + width];
            for (dst, &x) in row[start..start + count].iter_mut().zip(indices.iter()) {
                *dst = input[x as usize];
            }
            written += count;
            if written >= INTERVAL {
                checkpoint()?;
                written = 0;
            }
        }
    }
    checkpoint()?;
    Ok(true)
}

/// Whole-frame helper used by tests and the renderer parity check.
pub fn motion_tile_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &MotionTileGrade,
) -> bool {
    match apply_motion_tile_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    }) {
        Ok(applied) => applied,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(tile_width: f32, tile_height: f32, mirror: bool, phase: f32) -> MotionTileGrade {
        MotionTileGrade::new(
            [2.0, 2.0],
            tile_width,
            tile_height,
            100.0,
            100.0,
            mirror,
            phase,
            0.0,
        )
        .expect("valid grade")
    }

    fn ramp(width: usize, height: usize) -> Vec<[f32; 4]> {
        (0..width * height)
            .map(|index| [index as f32, (index * 2) as f32, 1.0, 1.0])
            .collect()
    }

    #[test]
    fn range_validation_rejects_impossible_parameters() {
        assert_eq!(
            MotionTileGrade::new([0.0, 0.0], -1.0, 100.0, 100.0, 100.0, false, 0.0, 0.0)
                .unwrap_err(),
            MotionTileError::TileWidth
        );
        assert_eq!(
            MotionTileGrade::new([0.0, 0.0], 100.0, 100.0, 100.0, 100.0, false, f32::NAN, 0.0)
                .unwrap_err(),
            MotionTileError::Phase
        );
        assert_eq!(
            MotionTileGrade::new([0.0, 0.0], 100.0, 100.0, 100.0, 100.0, false, 0.0, 1.5)
                .unwrap_err(),
            MotionTileError::HorizontalPhase
        );
        assert_eq!(
            MotionTileGrade::new(
                [f32::INFINITY, 0.0],
                100.0,
                100.0,
                100.0,
                100.0,
                false,
                0.0,
                0.0
            )
            .unwrap_err(),
            MotionTileError::Center
        );
    }

    #[test]
    fn identity_tile_copies_the_frame() {
        let grade = MotionTileGrade::new([1.5, 1.0], 100.0, 100.0, 100.0, 100.0, false, 0.0, 0.0)
            .expect("identity grade");
        let mut frame = ramp(3, 2);
        let original = frame.clone();
        assert!(motion_tile_frame_f32(&mut frame, 3, 2, &grade));
        assert_eq!(frame, original);
        assert!(grade.is_identity());
    }

    #[test]
    fn mirrored_edge_tiles_flip_the_neighbouring_tile() {
        let mut grade = grade(50.0, 100.0, true, 0.0);
        grade.center = [0.0, 0.5];
        // A 4 px tile on an 8 px frame: tile 1 covers x = 2..5 and mirrors.
        assert_eq!(grade.source_pixel(0, 0, 8, 1), (5, 0));
        assert_eq!(grade.source_pixel(2, 0, 8, 1), (7, 0));
        assert_eq!(grade.source_pixel(3, 0, 8, 1), (5, 0));
    }

    #[test]
    fn plain_tiles_repeat_the_source_without_mirroring() {
        let mut grade = grade(50.0, 100.0, false, 0.0);
        grade.center = [0.0, 0.5];
        assert_eq!(grade.source_pixel(0, 0, 8, 1), (5, 0));
        assert_eq!(grade.source_pixel(1, 0, 8, 1), (7, 0));
        assert_eq!(grade.source_pixel(2, 0, 8, 1), (1, 0));
        // The tiling repeats every tile width in destination pixels.
        assert_eq!(
            grade.source_pixel(4, 0, 8, 1),
            grade.source_pixel(0, 0, 8, 1)
        );
    }

    #[test]
    fn whole_pixel_phase_rotates_the_tiling_window() {
        let grade = MotionTileGrade::new([2.0, 0.5], 100.0, 100.0, 100.0, 100.0, false, 1.0, 0.0)
            .expect("phase grade");
        let mut frame: Vec<[f32; 4]> = vec![
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [2.0, 0.0, 0.0, 1.0],
            [3.0, 0.0, 0.0, 1.0],
        ];
        assert!(motion_tile_frame_f32(&mut frame, 4, 1, &grade));
        let shifted: Vec<f32> = frame.iter().map(|pixel| pixel[0]).collect();
        assert_eq!(shifted, vec![3.0, 0.0, 1.0, 2.0]);
    }

    #[test]
    fn transparent_pixels_stay_transparent_and_colour_is_not_clamped() {
        let grade = MotionTileGrade::new([1.0, 0.5], 100.0, 100.0, 100.0, 100.0, false, 0.0, 0.0)
            .expect("identity grade");
        let mut frame: Vec<[f32; 4]> = vec![[0.0, 0.0, 0.0, 0.0], [2.5, -0.5, 1.0, 1.0]];
        assert!(motion_tile_frame_f32(&mut frame, 2, 1, &grade));
        assert_eq!(frame[0], [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(frame[1], [2.5, -0.5, 1.0, 1.0]);
    }

    #[test]
    fn output_extent_above_the_frame_spreads_the_same_tiles() {
        let grade = MotionTileGrade::new([2.0, 2.0], 50.0, 50.0, 200.0, 200.0, false, 0.0, 0.0)
            .expect("output grade");
        assert_eq!(grade.source_pixel(0, 0, 4, 4), (0, 0));
        assert_eq!(grade.source_pixel(2, 2, 4, 4), (2, 2));
        assert_eq!(grade.source_pixel(4, 2, 4, 4), (0, 2));
    }

    #[test]
    fn blocked_execution_preserves_the_original_mapping_across_seams() {
        let (w, h) = (2063, 7);
        let input = ramp(w, h);
        for tile in [
            MotionTileGrade::new([1050.25, -8.5], 30.25, 45., 74.5, 104., true, -11.25, 0.32)
                .unwrap(),
            MotionTileGrade::new([0., 0.], 0., 0., 0., 30000., false, 0., 1.).unwrap(),
            MotionTileGrade::new([64., 0.], 150., 30000., 60., 0., false, 17.5, 0.25).unwrap(),
        ] {
            let mut result = input.clone();
            assert!(motion_tile_frame_f32(&mut result, w, h, &tile));
            let indices: Vec<_> = tile.source_indices(w as u32, h as u32).collect();
            assert_eq!(indices.len(), w + h);
            let original =
                |i: usize, extent: usize, center: f32, size: f32, scale: f32, shift: f32| {
                    let length = (extent as f32 * size / 100.).max(1.);
                    let q = (i as f32 + 0.5 - center) / (length * (scale / 100.).max(0.01)) + 0.5
                        - tile.phase / length
                        - shift;
                    let segment = q.floor();
                    let mut f = q - segment;
                    if tile.mirror_edges && (segment as i64).rem_euclid(2) == 1 {
                        f = 1. - f;
                    }
                    ((f * extent as f32).floor() as usize).min(extent - 1)
                };
            for (i, pixel) in result.iter().enumerate() {
                let x = original(
                    i % w,
                    w,
                    tile.center[0],
                    tile.tile_width_percent,
                    tile.output_width_percent,
                    tile.horizontal_phase,
                );
                let y = original(
                    i / w,
                    h,
                    tile.center[1],
                    tile.tile_height_percent,
                    tile.output_height_percent,
                    0.,
                );
                assert_eq!((indices[i % w], indices[w + i / w]), (x as u32, y as u32));
                assert_eq!(*pixel, input[y * w + x]);
            }
        }
    }

    #[test]
    fn cancellation_can_stop_a_wide_row_during_snapshot_and_remap() {
        let tile = grade(50., 100., false, 0.);
        let mut pixels = ramp(131072, 1);
        for stop in [2, 4] {
            let mut calls = 0;
            let result =
                apply_motion_tile_f32_controlled(&mut pixels, 131072, 1, &tile, &mut || {
                    calls += 1;
                    if calls == stop {
                        Err("cancelled")
                    } else {
                        Ok(())
                    }
                });
            assert_eq!(result, Err("cancelled"));
            if stop == 2 {
                assert_eq!(pixels, ramp(131072, 1));
            }
        }
    }

    #[test]
    fn gpu_controls_carry_the_resolved_tile_geometry() {
        let grade =
            MotionTileGrade::new([4.0, 3.0], 50.0, 25.0, 100.0, 200.0, true, 2.0, 0.5).unwrap();
        let controls = grade.gpu_controls(8, 8);
        assert_eq!(controls[0], 4.0);
        assert_eq!(controls[1], 2.0);
        assert_eq!(controls[2], 8.0);
        assert_eq!(controls[3], 16.0);
        assert_eq!(controls[4], 4.0);
        assert_eq!(controls[5], 3.0);
        assert_eq!(controls[6], 2.0);
        assert_eq!(controls[7], 2.0);
    }
}
