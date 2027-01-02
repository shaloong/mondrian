//! Stable screen-space binning for analytical primitives.
use crate::EffectFrameExtent;

/// Compact row-major tile lists. Each primitive belongs to every tile
/// intersected by its visible bounding box, exactly once, in input order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderedTileIndex {
    words: Vec<u32>,
}

impl OrderedTileIndex {
    /// Clip half-open pixel rectangles [left, top, right, bottom] to extent.
    /// Reject invalid tile sizes, overflows, excessive work and allocation
    /// failures. Empty or inverted rectangles retain their ID but emit no hits.
    /// `max_entries` excludes the fixed offset table.
    pub fn build(
        extent: EffectFrameExtent,
        edge: u32,
        bounds: &[[u32; 4]],
        max_entries: u32,
        max_per_tile: u32,
    ) -> Option<Self> {
        if edge == 0 || bounds.len() > u32::MAX as usize {
            return None;
        }
        let cols = extent.width().div_ceil(edge);
        let rows = extent.height().div_ceil(edge);
        let tiles = cols.checked_mul(rows)?;
        let header = tiles.checked_add(1)?;
        let visit = |[x0, y0, x1, y1]: [u32; 4], update: &mut dyn FnMut(usize) -> Option<()>| {
            let x1 = x1.min(extent.width());
            let y1 = y1.min(extent.height());
            if x0 < x1 && y0 < y1 {
                for y in y0 / edge..y1.div_ceil(edge) {
                    for x in x0 / edge..x1.div_ceil(edge) {
                        update((y * cols + x) as usize)?;
                    }
                }
            }
            Some(())
        };
        let mut words = Vec::new();
        words.try_reserve_exact(header as usize).ok()?;
        words.resize(header as usize, 0u32);
        let mut remaining = max_entries.min(u32::MAX - header);
        for &rect in bounds {
            visit(rect, &mut |i| {
                remaining = remaining.checked_sub(1)?;
                if words[i] == max_per_tile {
                    return None;
                }
                words[i] += 1;
                Some(())
            })?;
        }

        // Store exclusive ends, then consume them backwards as insertion
        // cursors. This leaves the starts in place, with one final sentinel.
        let mut end = header;
        for slot in &mut words {
            end += *slot;
            *slot = end;
        }
        words.try_reserve_exact((end - header) as usize).ok()?;
        words.resize(end as usize, 0);
        for (id, &rect) in bounds.iter().enumerate().rev() {
            visit(rect, &mut |i| {
                words[i] -= 1;
                let dst = words[i] as usize;
                words[dst] = id as u32;
                Some(())
            })?;
        }
        Some(Self { words })
    }

    /// Absolute offsets for tiles 0..=tile_count, followed by primitive IDs.
    /// Tile i uses the half-open slice `words[words[i]..words[i + 1]]`.
    pub fn words(&self) -> &[u32] {
        &self.words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_tile_index_clips_and_preserves_painter_order() {
        let extent = EffectFrameExtent::new(5, 3);
        let bounds = [
            [2, 0, 5, 2],
            [1, 1, 3, 4],
            [4, 2, u32::MAX, u32::MAX],
            [4, 0, 4, 2],
            [6, 1, 9, 1],
            [2, 0, 4, 1],
        ];
        let tiles = OrderedTileIndex::build(extent, 2, &bounds, 8, 3).unwrap();
        assert_eq!(
            tiles.words(),
            &[7, 8, 11, 12, 13, 14, 15, 1, 0, 1, 5, 0, 1, 1, 2]
        );
        assert!(OrderedTileIndex::build(extent, 2, &bounds, 7, 3).is_none());
        assert!(OrderedTileIndex::build(extent, 2, &bounds, 8, 2).is_none());
    }

    #[test]
    fn ordered_tile_index_checks_header_and_empty_extents() {
        let empty = EffectFrameExtent::new(0, 7);
        assert_eq!(
            OrderedTileIndex::build(empty, 1, &[], 0, 0).unwrap().words(),
            &[1]
        );
        assert!(OrderedTileIndex::build(empty, 0, &[], 0, 0).is_none());
        assert!(
            OrderedTileIndex::build(EffectFrameExtent::new(u32::MAX, 1), 1, &[], 0, 0).is_none()
        );
    }
}
