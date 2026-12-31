//! Source-grid sensor defect detection and ordered local repair patches.

mod author;

use std::hash::{Hash, Hasher};

use mondrian_core::ImageSampling;

use crate::paint::{OrderedTileGrid, OrderedTiles, TileSupport, ORDERED_TILE_EDGE};
use crate::{
    materialize_finite_coverage_controlled, EffectAlphaConsumer, EffectFloatExecutionError,
    EffectFloatFrame, EffectFrameExtent, EffectProcessorControl, EffectRasterBounds,
};

pub use author::{PatchFill, PatchShape, RepairAnchor, RepairPatch, RepairPatches};

type Pixel = [f32; 4];
const MIN_COVERAGE: f32 = 1.0e-6;
pub const DEFAULT_TOLERANCE: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeadPixelFixerError {
    #[error("invalid dead pixel repair patch")]
    InvalidPatch,
    #[error("dead pixel repair exceeds the patch budget")]
    PatchBudget,
    #[error("dead pixel repair requires a complete source raster")]
    InvalidRaster,
    #[error("automatic dead pixel repair requires unit source sampling")]
    ResampledDetection,
    #[error("dead pixel repair exceeds the raster tile budget")]
    TileBudget,
    #[error("dead pixel detection tolerance must be in 0..=1")]
    InvalidTolerance,
    #[error("dead pixel grid falloff must be in 0..=2")]
    InvalidGridFalloff,
    #[error("invalid repair tracking anchor")]
    InvalidAnchor,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeadPixelGrade {
    automatic: bool,
    tolerance: f32,
    repair_mask: bool,
    grid_falloff: f32,
    patches: Vec<FramePatch>,
}

/// Resolve the tracking sample once. Keeping the original relative donor
/// displacement prevents rounding changes when a half-pixel clone moves.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FramePatch {
    center: [f32; 2],
    size: [f32; 2],
    feather: f32,
    shape: PatchShape,
    clone_offset: Option<[f32; 2]>,
}

impl FramePatch {
    fn resolve(patch: RepairPatch, follow: Option<RepairAnchor>) -> Self {
        Self {
            center: patch.projected(follow).center,
            size: patch.size,
            feather: patch.feather,
            shape: patch.shape,
            clone_offset: patch.clone_offset(),
        }
    }
}

impl DeadPixelGrade {
    /// Validate automatic detection, masked repair and the authored patch collection.
    pub fn new(
        automatic: bool,
        tolerance: f32,
        repair_mask: bool,
        patches: &RepairPatches,
        grid_falloff: f32,
        follow: Option<RepairAnchor>,
    ) -> Result<Self, DeadPixelFixerError> {
        if !(0.0..=1.0).contains(&tolerance) {
            return Err(DeadPixelFixerError::InvalidTolerance);
        }
        if !(0.0..=2.0).contains(&grid_falloff) {
            return Err(DeadPixelFixerError::InvalidGridFalloff);
        }
        Ok(Self {
            automatic,
            tolerance,
            repair_mask,
            grid_falloff,
            patches: patches
                .as_slice()
                .iter()
                .copied()
                .filter(|patch| patch.enabled)
                .map(|patch| FramePatch::resolve(patch, follow))
                .collect(),
        })
    }

    /// Whether the current patch set leaves the source unchanged.
    pub fn is_identity(&self) -> bool {
        !self.automatic && self.patches.is_empty() && !self.repair_mask
    }

    /// Whether automatic detection requires one sample per source pixel.
    pub const fn requires_unit_sampling(&self) -> bool {
        self.automatic
    }

    /// Estimate relative processing cost for the active repair regions.
    pub fn estimated_cost(&self) -> u32 {
        2 + 20 * u32::from(self.automatic) + self.patches.len() as u32
    }

    pub(crate) fn scratch_bytes(&self, width: u32, height: u32) -> usize {
        if self.patches.is_empty() {
            0
        } else {
            crate::paint::ordered_tile_scratch_bytes([width, height]) + self.patches.len() * 128
        }
    }

    /// Prepare grid-specific repair data for GPU upload.
    pub fn gpu_packet(
        &self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
    ) -> Result<DeadPixelGpuPacket, DeadPixelFixerError> {
        let prepared = self.prepare(source, stage, sampling)?;
        let grid = prepared.grid;
        let (columns, ranges, indices) = prepared.tiles.map_or_else(
            || (0, Vec::new(), Vec::new()),
            |tiles| (tiles.tile_extent[0], tiles.ranges, tiles.stamp_indices),
        );
        Ok(DeadPixelGpuPacket {
            settings: [
                [
                    grid.pixel_step[0],
                    grid.pixel_step[1],
                    grid.origin[0],
                    grid.origin[1],
                ]
                .map(f32::to_bits),
                [
                    self.tolerance.to_bits(),
                    u32::from(self.automatic),
                    u32::from(self.repair_mask),
                    columns,
                ],
            ],
            patches: prepared.patches.into_iter().map(RasterPatch::pack).collect(),
            ranges,
            indices,
        })
    }

    /// Apply the repair regions to a Float32 image with caller-owned checkpoints.
    pub fn render_cpu<E: From<DeadPixelFixerError>>(
        &self,
        input: &[Pixel],
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<Pixel>, E> {
        let [width, height] = [stage.extent().width(), stage.extent().height()];
        if (width as usize).checked_mul(height as usize) != Some(input.len()) {
            return Err(DeadPixelFixerError::InvalidRaster.into());
        }
        checkpoint()?;
        let prepared = self.prepare(source, stage, sampling)?;
        let mut output = Vec::with_capacity(input.len());
        for y in 0..height {
            checkpoint()?;
            for x in 0..width {
                let coordinate = [x, y];
                let position = coordinate.map(|value| value as i32);
                let center = input[y as usize * width as usize + x as usize];
                let mut repaired = center;
                let mut weight = 0.0_f32;
                if covered(center) {
                    if self.automatic {
                        repaired = detect(input, [width, height], position, center, self.tolerance);
                        if repaired != center {
                            weight = 1.0;
                        }
                    }
                    if let Some(tiles) = &prepared.tiles {
                        let point = std::array::from_fn(|axis| {
                            ((coordinate[axis] as f32 + 0.5) + prepared.grid.origin[axis])
                                * prepared.grid.pixel_step[axis]
                        });
                        for &index in tiles.for_pixel(coordinate) {
                            let patch = prepared.patches[index as usize];
                            let amount = patch.weight(point);
                            if amount <= 0.0 {
                                continue;
                            }
                            if let Some(donor) = patch.donor(input, prepared.grid, position) {
                                for (value, sample) in repaired[..3].iter_mut().zip(donor) {
                                    *value = *value * (1.0 - amount) + sample * amount;
                                }
                                weight = weight.max(amount);
                            }
                        }
                    }
                }
                output.push(if self.repair_mask {
                    [weight, weight, weight, center[3]]
                } else {
                    repaired
                });
            }
        }
        checkpoint()?;
        Ok(output)
    }

    fn prepare(
        &self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
    ) -> Result<PreparedRepair, DeadPixelFixerError> {
        if self.requires_unit_sampling() && !sampling.is_unit_scale() {
            return Err(DeadPixelFixerError::ResampledDetection);
        }
        if stage.extent().width() > i32::MAX as u32 || stage.extent().height() > i32::MAX as u32 {
            return Err(DeadPixelFixerError::InvalidRaster);
        }
        let rates = sampling.render_scale().map(|value| value.to_f64() as f32);
        let grid = OrderedTileGrid {
            extent: [stage.extent().width(), stage.extent().height()],
            pixel_step: [
                sampling.sample_aspect_ratio().to_f64() as f32 / rates[0],
                rates[1].recip(),
            ],
            origin: stage.origin_half_pixels().map(|origin| 0.5 * origin as f32),
        };
        let extent = [
            source.width() as f32 * grid.pixel_step[0],
            source.height() as f32 * grid.pixel_step[1],
        ];
        let patches: Vec<_> = self
            .patches
            .iter()
            .map(|&patch| RasterPatch::new(patch, extent, grid, self.grid_falloff))
            .collect();
        let tiles = if patches.is_empty() {
            None
        } else {
            let supports: Vec<_> = patches
                .iter()
                .map(|patch| TileSupport {
                    center: patch.center,
                    support_radius: patch.support_radius,
                })
                .collect();
            Some(
                OrderedTiles::for_grid(grid, &supports)
                    .map_err(|_| DeadPixelFixerError::TileBudget)?,
            )
        };
        Ok(PreparedRepair { grid, patches, tiles })
    }
}

impl Hash for DeadPixelGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.automatic.hash(state);
        self.tolerance.to_bits().hash(state);
        self.repair_mask.hash(state);
        self.grid_falloff.to_bits().hash(state);
        self.patches.len().hash(state);
        for patch in &self.patches {
            patch.center.map(f32::to_bits).hash(state);
            patch.size.map(f32::to_bits).hash(state);
            patch.feather.to_bits().hash(state);
            patch.shape.hash(state);
            patch.clone_offset.map(|offset| offset.map(f32::to_bits)).hash(state);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DeadPixelGpuPacket {
    pub settings: [[u32; 4]; 2],
    pub patches: Vec<[[u32; 4]; 3]>,
    pub ranges: Vec<[u32; 2]>,
    pub indices: Vec<u32>,
}

impl DeadPixelGpuPacket {
    pub const TILE_EDGE: u32 = ORDERED_TILE_EDGE;

    /// Byte counts for the three GPU storage bindings in binding order.
    pub fn storage_bytes(&self) -> [u64; 3] {
        [
            self.patches.len() as u64 * 48,
            self.ranges.len() as u64 * 8,
            self.indices.len() as u64 * 4,
        ]
    }
}

struct PreparedRepair {
    grid: OrderedTileGrid,
    patches: Vec<RasterPatch>,
    tiles: Option<OrderedTiles>,
}

#[derive(Clone, Copy)]
struct RasterPatch {
    center: [f32; 2],
    inverse_radii: [f32; 2],
    support_radius: f32,
    feather: f32,
    shape: PatchShape,
    fill: RasterFill,
    grid_falloff: f32,
}

#[derive(Clone, Copy)]
enum RasterFill {
    Grid([i32; 4]),
    Clone([i32; 2]),
}

impl RasterPatch {
    fn new(patch: FramePatch, extent: [f32; 2], grid: OrderedTileGrid, grid_falloff: f32) -> Self {
        let center = std::array::from_fn(|axis| patch.center[axis] * extent[axis]);
        let radii = patch.size.map(|size| size * 0.5);
        let grid_center =
            |axis: usize| center[axis] / grid.pixel_step[axis] - grid.origin[axis] - 0.5;
        let fill = match patch.clone_offset {
            None => {
                let edge = |axis| radii[axis] / grid.pixel_step[axis];
                RasterFill::Grid([
                    ((grid_center(0) - edge(0)).ceil() as i32).saturating_sub(1),
                    ((grid_center(0) + edge(0)).floor() as i32).saturating_add(1),
                    ((grid_center(1) - edge(1)).ceil() as i32).saturating_sub(1),
                    ((grid_center(1) + edge(1)).floor() as i32).saturating_add(1),
                ])
            }
            Some(offset) => RasterFill::Clone(std::array::from_fn(|axis| {
                (offset[axis] * extent[axis] / grid.pixel_step[axis]).round() as i32
            })),
        };
        Self {
            center,
            inverse_radii: radii.map(f32::recip),
            support_radius: radii[0].max(radii[1]),
            feather: patch.feather,
            shape: patch.shape,
            fill,
            grid_falloff,
        }
    }

    fn weight(self, point: [f32; 2]) -> f32 {
        let [dx, dy] = std::array::from_fn(|axis| {
            (point[axis] - self.center[axis]) * self.inverse_radii[axis]
        });
        let radius = match self.shape {
            PatchShape::Ellipse => (dx * dx + dy * dy).sqrt(),
            PatchShape::Rectangle => dx.abs().max(dy.abs()),
        };
        if radius > 1.0 {
            0.0
        } else if self.feather == 0.0 {
            1.0
        } else {
            ((1.0 - radius) / self.feather).clamp(0.0, 1.0)
        }
    }

    fn donor(self, input: &[Pixel], grid: OrderedTileGrid, [x, y]: [i32; 2]) -> Option<[f32; 3]> {
        match self.fill {
            RasterFill::Clone([dx, dy]) => {
                let donor = lookup(input, grid.extent, [x.checked_add(dx)?, y.checked_add(dy)?])?;
                covered(donor).then_some([donor[0], donor[1], donor[2]])
            }
            RasterFill::Grid([left, right, top, bottom]) => {
                let mut total = 0.0;
                let mut average = [0.0; 3];
                for (point, distance) in [
                    ([left, y], x.abs_diff(left) as f32 * grid.pixel_step[0]),
                    ([right, y], x.abs_diff(right) as f32 * grid.pixel_step[0]),
                    ([x, top], y.abs_diff(top) as f32 * grid.pixel_step[1]),
                    ([x, bottom], y.abs_diff(bottom) as f32 * grid.pixel_step[1]),
                ] {
                    if let Some(pixel) =
                        lookup(input, grid.extent, point).filter(|&pixel| covered(pixel))
                    {
                        let inverse = distance.max(1.0e-6).recip();
                        let weight = if self.grid_falloff == 1.0 {
                            inverse
                        } else {
                            inverse.powf(self.grid_falloff)
                        };
                        total += weight;
                        let fraction = weight / total;
                        for (value, sample) in average.iter_mut().zip(pixel) {
                            *value = *value * (1.0 - fraction) + sample * fraction;
                        }
                    }
                }
                (total > 0.0).then_some(average)
            }
        }
    }

    fn pack(self) -> [[u32; 4]; 3] {
        let (mode, donors) = match self.fill {
            RasterFill::Grid(bounds) => (0, bounds),
            RasterFill::Clone([x, y]) => (1, [x, y, 0, 0]),
        };
        [
            [
                self.center[0],
                self.center[1],
                self.inverse_radii[0],
                self.inverse_radii[1],
            ]
            .map(f32::to_bits),
            [
                self.feather.to_bits(),
                u32::from(self.shape == PatchShape::Rectangle),
                mode,
                self.grid_falloff.to_bits(),
            ],
            donors.map(|value| value as u32),
        ]
    }
}

fn covered(pixel: Pixel) -> bool {
    pixel[3].is_finite() && pixel[3] > MIN_COVERAGE
}

fn lookup(input: &[Pixel], [width, height]: [u32; 2], [x, y]: [i32; 2]) -> Option<Pixel> {
    let [x, y] = [x as u32, y as u32];
    (x < width && y < height).then(|| input[y as usize * width as usize + x as usize])
}

fn detect(
    input: &[Pixel],
    [width, height]: [u32; 2],
    [x, y]: [i32; 2],
    mut center: Pixel,
    tolerance: f32,
) -> Pixel {
    let mut samples = [[0.0_f32; 8]; 3];
    let mut counts = [0; 3];
    for row in (y - 1).max(0)..=(y + 1).min(height as i32 - 1) {
        for column in (x - 1).max(0)..=(x + 1).min(width as i32 - 1) {
            if [column, row] == [x, y] {
                continue;
            }
            let neighbor = input[row as usize * width as usize + column as usize];
            if covered(neighbor) {
                for ((ring, count), value) in samples.iter_mut().zip(&mut counts).zip(neighbor) {
                    if value.is_finite() {
                        ring[*count] = value;
                        *count += 1;
                    }
                }
            }
        }
    }
    for ((channel, ring), count) in center.iter_mut().zip(&mut samples).zip(counts) {
        if count < 3 || !channel.is_finite() {
            continue;
        }
        let ring = &mut ring[..count];
        let (low, high) =
            ring.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), &value| {
                (low.min(value), high.max(value))
            });
        let gap = (low - *channel).max(*channel - high);
        if gap > 0.0 {
            ring.sort_unstable_by(f32::total_cmp);
            let median = ring[(count - 1) / 2] * 0.5 + ring[count / 2] * 0.5;
            if gap > tolerance * median.abs().max(1.0) {
                *channel = median;
            }
        }
    }
    center
}

pub(crate) fn execute_dead_pixel_node(
    frame: EffectFloatFrame,
    raster_stage: crate::EffectRasterStage,
    grade: &DeadPixelGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if frame.is_empty() || grade.is_identity() {
        return Ok(frame);
    }
    let (source, bounds) = raster_stage.bind(frame.extent())?;
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut frame = materialize_finite_coverage_controlled(
        frame,
        EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    *frame.allocation_mut() = grade.render_cpu(
        frame.pixels(),
        source,
        bounds,
        frame.sampling(),
        &mut checkpoint,
    )?;
    frame.view().validate_controlled(&mut checkpoint)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(id: u32, center: [f32; 2], fill: PatchFill) -> RepairPatch {
        RepairPatch {
            id,
            center,
            follow_anchor: None,
            size: [1.0; 2],
            feather: 0.0,
            shape: PatchShape::Ellipse,
            fill,
            enabled: true,
        }
    }

    fn render(
        input: &[Pixel],
        size: [u32; 2],
        automatic: bool,
        mask: bool,
        patches: Vec<RepairPatch>,
    ) -> Vec<Pixel> {
        let extent = EffectFrameExtent::new(size[0], size[1]);
        let patches = RepairPatches::try_from(patches).unwrap();
        DeadPixelGrade::new(automatic, DEFAULT_TOLERANCE, mask, &patches, 1.0, None)
            .unwrap()
            .render_cpu::<DeadPixelFixerError>(
                input,
                extent,
                EffectRasterBounds::from_extent(extent),
                ImageSampling::UNIT_SQUARE,
                &mut || Ok(()),
            )
            .unwrap()
    }

    #[test]
    fn automatic_repairs_only_isolated_channels_without_touching_coverage() {
        let mut pixels = vec![[0.3, 0.5, -6.0, 1.0]; 25];
        pixels[0] = [99.0, 20.0, 40.0, 0.0];
        pixels[12] = [9.0, 0.51, -30.0, 0.4];
        let output = render(&pixels, [5, 5], true, false, Vec::new());
        assert_eq!(output[0], pixels[0]);
        assert_eq!(output[12], [0.3, 0.51, -6.0, 0.4]);
        assert_eq!(
            output.iter().zip(&pixels).filter(|(a, b)| a != b).count(),
            1
        );
        let mask = render(&pixels, [5, 5], true, true, Vec::new());
        assert_eq!(mask[12], [1.0, 1.0, 1.0, 0.4]);
        assert_eq!(mask[13], [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn grid_repair_interpolates_original_border_without_wrapping_at_the_edge() {
        let mut pixels = vec![[0.25, 0.5, 2.0, 1.0]; 25];
        pixels[12] = [0.0, 1.5, 9.0, 0.65];
        pixels[0] = [1.0, 4.0, -6.0, 1.0];
        pixels[1] = [99.0, 99.0, 99.0, 0.0];
        let output = render(
            &pixels,
            [5, 5],
            false,
            false,
            vec![
                patch(1, [0.5, 0.5], PatchFill::Grid),
                patch(2, [0.1, 0.1], PatchFill::Grid),
            ],
        );
        assert_eq!(output[12], [0.25, 0.5, 2.0, 0.65]);
        assert_eq!(output[0], [0.25, 0.5, 2.0, 1.0]);
        assert_eq!(output[1], pixels[1]);
    }

    #[test]
    fn grid_falloff_varies_the_physical_donor_weights_and_gpu_packet() {
        let mut grid = patch(1, [0.5, 0.5], PatchFill::Grid);
        grid.size = [3.0, 1.0];
        let patches = RepairPatches::try_from(vec![grid]).unwrap();
        let mut pixels = [[0.0, 0.0, 0.0, 1.0]; 5];
        pixels[4][0] = 1.0;
        let extent = EffectFrameExtent::new(5, 1);
        let stage = EffectRasterBounds::from_extent(extent);
        let sampling = ImageSampling::UNIT_SQUARE;
        // Pixel x=1 has donors at grid distance one and three.
        for (falloff, expected) in [(0.0, 0.5), (1.0, 0.25), (2.0, 0.1)] {
            let grade =
                DeadPixelGrade::new(false, DEFAULT_TOLERANCE, false, &patches, falloff, None)
                    .unwrap();
            let rendered = grade
                .render_cpu::<DeadPixelFixerError>(&pixels, extent, stage, sampling, &mut || Ok(()))
                .unwrap();
            assert!((rendered[1][0] - expected).abs() < 1.0e-6);
            let packet = grade.gpu_packet(extent, stage, sampling).unwrap();
            assert_eq!(packet.patches[0][1][3], falloff.to_bits());
        }
        assert!(
            DeadPixelGrade::new(false, DEFAULT_TOLERANCE, false, &patches, f32::NAN, None).is_err()
        );
    }

    #[test]
    fn follow_preserves_clone_displacement_and_does_not_pin_offscreen_donors() {
        let mut clone = patch(1, [0.25, 0.5], PatchFill::Clone { center: [0.75, 0.5] });
        clone.follow_anchor = Some(RepairAnchor::try_from([0.25, 0.5]).unwrap());
        let follow = Some(RepairAnchor::try_from([0.75, 0.5]).unwrap());
        let projected = clone.projected(follow);
        assert_eq!(projected.center, [0.75, 0.5]);
        assert_eq!(projected.fill, PatchFill::Clone { center: [1.25, 0.5] });
        let patches = RepairPatches::try_from(vec![clone]).unwrap();
        let extent = EffectFrameExtent::new(10, 1);
        let stage = EffectRasterBounds::from_extent(extent);
        let grade = DeadPixelGrade::new(false, 0.0, false, &patches, 1.0, follow).unwrap();
        let pixels: [[f32; 4]; 10] = std::array::from_fn(|i| [i as f32, 0.0, 0.0, 1.0]);
        assert_eq!(
            grade
                .render_cpu::<DeadPixelFixerError>(
                    &pixels,
                    extent,
                    stage,
                    ImageSampling::UNIT_SQUARE,
                    &mut || Ok(())
                )
                .unwrap(),
            pixels
        );
        assert!(RepairAnchor::try_from([f32::NAN, 0.0]).is_err());
    }

    #[test]
    fn clone_reads_original_raster_and_disabled_patches_never_apply() {
        let center = |x| [(x as f32 + 0.5) / 9.0, 0.5];
        let mut pixels = vec![[0.1, 0.2, 0.3, 1.0]; 27];
        pixels[11] = [0.25, 0.5, 0.75, 0.4];
        pixels[15] = [0.75, 2.0, -0.5, 1.0];
        let mut disabled = patch(3, center(6), PatchFill::Clone { center: center(0) });
        disabled.enabled = false;
        let output = render(
            &pixels,
            [9, 3],
            false,
            false,
            vec![
                patch(1, center(2), PatchFill::Clone { center: center(6) }),
                patch(2, center(4), PatchFill::Clone { center: center(2) }),
                disabled,
            ],
        );
        assert_eq!(output[11], [0.75, 2.0, -0.5, 0.4]);
        assert_eq!(output[13], [0.25, 0.5, 0.75, 1.0]);
        assert_eq!(output[15], pixels[15]);
    }

    #[test]
    fn patch_state_preserves_other_parameters_and_rejects_duplicate_ids() {
        let repair = patch(1, [0.5, 0.25], PatchFill::Grid);
        assert!(RepairPatches::try_from(vec![repair, repair]).is_err());
        let patches = RepairPatches::try_from(vec![repair]).unwrap();
        let mut params = serde_json::json!({ "unrelated": true });
        patches.store_in_params(&mut params).unwrap();
        assert_eq!(params["unrelated"], true);
        assert_eq!(RepairPatches::from_params(&params).unwrap(), patches);
        assert_eq!(patches.next_identity().unwrap(), 2);
    }
}
