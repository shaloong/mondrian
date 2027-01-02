//! Stable tile buckets for compositing ordered brush stamps.

pub const TILE_EDGE: u32 = 32;
const MAX_TILES: u32 = 262_144;
const MAX_REFERENCES: u32 = 8 * 1024 * 1024;

pub(crate) fn tile_scratch_bytes([width, height]: [u32; 2]) -> usize {
    let tiles = u64::from(width.div_ceil(TILE_EDGE))
        .saturating_mul(u64::from(height.div_ceil(TILE_EDGE)))
        .min(u64::from(MAX_TILES)) as usize;
    tiles * 16 + MAX_REFERENCES as usize * 4
}

#[derive(Clone, Copy, Debug)]
pub struct StampBounds {
    pub center: [f32; 2],
    pub support_radius: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PaintGrid {
    pub extent: [u32; 2],
    pub pixel_step: [f32; 2],
    pub origin: [f32; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileError {
    InvalidGrid,
    InvalidStamp,
    TileBudgetExceeded,
}

#[derive(Debug)]
pub struct PaintTiles {
    pub tile_extent: [u32; 2],
    pub ranges: Vec<[u32; 2]>,
    pub stamp_indices: Vec<u32>,
}

impl PaintTiles {
    /// Index the stamp bounds by the tiles they overlap on the raster grid.
    pub fn for_grid(grid: PaintGrid, stamps: &[StampBounds]) -> Result<Self, TileError> {
        Self::bounded(grid, stamps, MAX_REFERENCES)
    }

    fn bounded(grid: PaintGrid, stamps: &[StampBounds], budget: u32) -> Result<Self, TileError> {
        if grid.pixel_step.iter().any(|step| !step.is_finite() || *step <= 0.0)
            || grid.origin.iter().any(|origin| !origin.is_finite())
        {
            return Err(TileError::InvalidGrid);
        }
        let tile_extent = grid.extent.map(|extent| extent.div_ceil(TILE_EDGE));
        let tile_count = tile_extent[0]
            .checked_mul(tile_extent[1])
            .filter(|count| *count <= MAX_TILES)
            .ok_or(TileError::TileBudgetExceeded)?;
        let mut counts = vec![0; tile_count as usize];
        let mut total = 0u32;
        let mut stamp_tiles = Vec::with_capacity(stamps.len());
        let mut visit = |rect: [[u32; 2]; 2]| {
            let [left, right] = rect[0];
            let [top, bottom] = rect[1];
            let count = (right - left) * (bottom - top);
            total = total
                .checked_add(count)
                .filter(|sum| *sum <= budget)
                .ok_or(TileError::TileBudgetExceeded)?;
            for row in top..bottom {
                for column in left..right {
                    counts[(row * tile_extent[0] + column) as usize] += 1;
                }
            }
            Ok(())
        };
        for &stamp in stamps {
            let rect = grid.tiles_for(stamp)?;
            if let Some(rect) = rect {
                visit(rect)?;
            }
            stamp_tiles.push(rect);
        }

        let mut next: Vec<_> = counts
            .iter()
            .scan(0, |offset, &count| {
                let start = *offset;
                *offset += count;
                Some(start)
            })
            .collect();
        let ranges = next
            .iter()
            .zip(&counts)
            .map(|(&start, &count)| [start, start + count])
            .collect();
        let mut stamp_indices = vec![0; total as usize];
        for (index, rect) in stamp_tiles.into_iter().enumerate() {
            let Some([[left, right], [top, bottom]]) = rect else {
                continue;
            };
            let index = u32::try_from(index).map_err(|_| TileError::TileBudgetExceeded)?;
            for row in top..bottom {
                for column in left..right {
                    let cursor = &mut next[(row * tile_extent[0] + column) as usize];
                    stamp_indices[*cursor as usize] = index;
                    *cursor += 1;
                }
            }
        }
        Ok(Self { tile_extent, ranges, stamp_indices })
    }

    /// Borrow the ordered stamp indices for the tile containing this pixel.
    pub fn for_pixel(&self, [x, y]: [u32; 2]) -> &[u32] {
        let [column, row] = [x / TILE_EDGE, y / TILE_EDGE];
        if column >= self.tile_extent[0] || row >= self.tile_extent[1] {
            return &[];
        }
        let [start, end] = self.ranges[(row * self.tile_extent[0] + column) as usize];
        &self.stamp_indices[start as usize..end as usize]
    }
}

impl PaintGrid {
    fn tiles_for(self, stamp: StampBounds) -> Result<Option<[[u32; 2]; 2]>, TileError> {
        if stamp.support_radius <= 0.0
            || !stamp.support_radius.is_finite()
            || stamp.center.iter().any(|value| !value.is_finite())
        {
            return Err(TileError::InvalidStamp);
        }
        let axis_bounds = |axis: usize| {
            let step = f64::from(self.pixel_step[axis]);
            let origin = f64::from(self.origin[axis]) + 0.5;
            let center = f64::from(stamp.center[axis]);
            let support = f64::from(stamp.support_radius);
            let extent = f64::from(self.extent[axis]);
            let start = ((center - support) / step - origin).ceil().clamp(0.0, extent) as u32;
            let end =
                (((center + support) / step - origin).floor() + 1.0).clamp(0.0, extent) as u32;
            (start < end).then(|| [start / TILE_EDGE, end.div_ceil(TILE_EDGE)])
        };
        Ok(axis_bounds(0).zip(axis_bounds(1)).map(|(x, y)| [x, y]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(center: [f32; 2], support_radius: f32) -> StampBounds {
        StampBounds { center, support_radius }
    }

    #[test]
    fn tiles_retain_original_order_and_ignore_completely_outside_stamps() {
        let grid = PaintGrid {
            extent: [81, 71],
            pixel_step: [1.0, 1.0],
            origin: [0.0, 0.0],
        };
        let stamps = [
            stamp([25.0, 24.0], 17.0),
            stamp([-35.0, 0.0], 7.0),
            stamp([31.0, 40.0], 9.0),
        ];
        let tiles = PaintTiles::for_grid(grid, &stamps).unwrap();
        assert_eq!(tiles.for_pixel([0, 0]), &[0, 2]);
        assert_eq!(tiles.for_pixel([33, 40]), &[0, 2]);
        assert!(tiles.for_pixel([80, 71]).is_empty());
        assert!(tiles.for_pixel([100, 71]).is_empty());
    }

    #[test]
    fn physical_support_is_conservative_under_non_square_sampling_and_half_pixel_origin() {
        let grid = PaintGrid {
            extent: [79, 65],
            pixel_step: [2.5, 0.75],
            origin: [-12.5, 3.5],
        };
        let stamps = [
            stamp([31.0, 18.0], 34.0),
            stamp([-15.0, 4.0], 10.0),
            stamp([120.5, 50.0], 22.5),
        ];
        let tiles = PaintTiles::for_grid(grid, &stamps).unwrap();
        let mut affected = [0; 3];
        for y in 0..grid.extent[1] {
            for x in 0..grid.extent[0] {
                for (index, s) in stamps.iter().enumerate() {
                    let point = [x, y].map(|pixel| pixel as f32 + 0.5);
                    let [dx, dy] = std::array::from_fn(|axis| {
                        (point[axis] + grid.origin[axis]) * grid.pixel_step[axis] - s.center[axis]
                    });
                    if dx.hypot(dy) <= s.support_radius {
                        affected[index] += 1;
                        assert!(tiles.for_pixel([x, y]).contains(&(index as u32)));
                    }
                }
            }
        }
        assert!(affected.iter().all(|&pixels| pixels > 0));
    }

    #[test]
    fn tile_reference_budget_fails_before_large_index_allocation() {
        let grid = PaintGrid {
            extent: [128, 128],
            pixel_step: [1.0, 1.0],
            origin: [0.0, 0.0],
        };
        let stamps = [stamp([64.0, 64.0], 128.0); 2];
        assert!(matches!(
            PaintTiles::bounded(grid, &stamps, 31),
            Err(TileError::TileBudgetExceeded)
        ));
        let full = PaintTiles::bounded(grid, &stamps, 32).unwrap();
        assert_eq!(full.stamp_indices.len(), 32);
        assert_eq!(full.for_pixel([127, 127]), &[0, 1]);
    }
}
