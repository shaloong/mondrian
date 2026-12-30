//! Screen-space geometry only. The source image stays on the device.
use super::{PixelPollyGrade, Scene};
use crate::{EffectFrameExtent, OrderedTileIndex};

const HEADER: usize = 44;
const MAX_CANDIDATES: u32 = 1024;

/// Immutable, extent-specific data shared by planning, costing and recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelPollyPacket {
    words: Vec<u32>,
    candidates: u64,
    samples: u64,
}

fn pair(value: f64) -> [u32; 2] {
    let hi = value as f32;
    [hi.to_bits(), ((value - f64::from(hi)) as f32).to_bits()]
}

fn packed(x: usize, y: usize) -> u32 {
    debug_assert!(x <= u16::MAX as usize && y <= u16::MAX as usize);
    x as u32 | ((y as u32) << 16)
}

impl PixelPollyPacket {
    /// Prepare a bounded read-only storage binding. Empty rectangles never
    /// produce a candidate, and excessive crowding rejects the complete pass.
    /// `limit` is the smaller of device binding and remaining chain budgets.
    #[must_use]
    pub fn prepare(grade: &PixelPollyGrade, extent: EffectFrameExtent, limit: u64) -> Option<Self> {
        let width = extent.width();
        let height = extent.height();
        let limit = (limit / 4).min(u64::from(u32::MAX)) as usize;
        if width == 0 || height == 0 || width.max(height) > u32::from(u16::MAX) || limit < HEADER {
            return None;
        }
        let scene = Scene::new(width as usize, height as usize, grade);
        let spacing = if grade.grid_spacing.fract() == 0.0 {
            grade.grid_spacing as u32
        } else {
            0
        };
        // Mode 0 is an exact pre-start copy. On a stationary integer grid
        // the pixel determines its own cell, even at one-pixel spacing.
        let mode = if grade.time_seconds < grade.start_time {
            0
        } else if scene.stationary() && spacing != 0 {
            1
        } else {
            2
        };
        let edge = (grade.grid_spacing as u32).clamp(4, 16);
        let cols = width.div_ceil(edge);
        let geometry = scene.geometry;
        let mut words = Vec::with_capacity(HEADER);
        words.extend([mode, spacing, edge, cols, 0, geometry.edge_count as u32]);
        words.extend(pair(geometry.circle_radius * geometry.circle_radius));
        for side in geometry.edges {
            words.extend(pair(side.ax));
            words.extend(pair(side.ay));
            words.extend(pair(side.nx));
            words.extend(pair(side.ny));
            words.push(u32::from(side.boundary_included));
        }
        debug_assert_eq!(words.len(), HEADER);
        let pixels = u64::from(width) * u64::from(height);
        if mode != 2 {
            return Some(Self {
                words,
                candidates: 0,
                samples: if mode == 0 { 0 } else { 16 * pixels },
            });
        }
        let offsets =
            (cols as usize).checked_mul(height.div_ceil(edge) as usize)?.checked_add(1)?;
        let available = limit.checked_sub(HEADER + offsets)?;
        let stride = if spacing == 0 { 16 } else { 11 };
        let mut samples = 0u64;
        let mut entries = 0usize;
        let mut bounds = Vec::new();
        // Pack visible transforms once. Grow geometrically within the
        // binding limit, without reserving an offscreen source-grid table.
        for id in 0..scene.count {
            let Some(piece) = scene.piece(id) else {
                continue;
            };
            let [x0, y0, x1, y1] = piece.bounds.map(|x| x as u32);
            samples += 16 * u64::from(x1 - x0) * u64::from(y1 - y0);
            let nx = x1.div_ceil(edge) - x0 / edge;
            let ny = y1.div_ceil(edge) - y0 / edge;
            entries = entries.checked_add((nx * ny) as usize)?;
            if entries.checked_add((bounds.len() + 1).checked_mul(stride)?)? > available {
                return None;
            }
            bounds.try_reserve(1).ok()?;
            bounds.push([x0, y0, x1, y1]);
            if words.capacity() - words.len() < stride {
                let more = words.len().max(1024).min(limit - words.len());
                words.try_reserve_exact(more).ok()?;
            }
            let [x0, y0, x1, y1] = piece.bounds;
            let [sx, sy, ex, ey] = piece.source;
            let tile = piece.tile;
            words.extend([packed(x0, y0), packed(x1, y1)]);
            words.extend(pair(tile.position[0]));
            words.extend(pair(tile.position[1]));
            words.extend(pair(tile.cos_phi));
            words.extend(pair(tile.sin_phi));
            words.push(packed(sx, sy));
            if spacing == 0 {
                words.push(packed(ex, ey));
                words.extend(pair(tile.center[0]));
                words.extend(pair(tile.center[1]));
            }
        }
        let index = OrderedTileIndex::build(extent, edge, &bounds, entries as u32, MAX_CANDIDATES)?;
        drop(bounds);
        let candidates = entries as u64 * u64::from(edge * edge);
        words.try_reserve_exact(index.words().len()).ok()?;
        words[4] = words.len() as u32;
        words.extend_from_slice(index.words());
        debug_assert!(words.len() <= limit);
        Some(Self { words, candidates, samples })
    }

    /// Storage binding in native u32 words.
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// Exact upload size including header, transforms and the stable index.
    pub fn upload_bytes(&self) -> u64 {
        self.words.len() as u64 * 4
    }

    /// Upper bounds for candidate visits and the actual 4×4 sample loop.
    pub fn coverage_work(&self) -> (u64, u64) {
        (self.candidates, self.samples)
    }
}
