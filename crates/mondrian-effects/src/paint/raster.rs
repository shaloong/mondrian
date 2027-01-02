//! CPU oracle for a sparse sequence of paint, clone, eraser and smudge strokes.

#[path = "brush.rs"]
mod brush;
pub(crate) use brush::spaced_path;
#[path = "composite.rs"]
mod composite;
#[path = "tiles.rs"]
pub(super) mod tiles;

use brush::{stamp_centers, BrushError};
use composite::{apply_stroke, associate, erase, sample_clone, straighten};
use tiles::{PaintTiles, StampBounds, TileError};

pub use brush::Tip;
pub use composite::PaintBlend;
pub use tiles::PaintGrid;

const MAX_STROKES: usize = 256;
const MAX_DABS: usize = 16_384;

pub(super) fn scratch_bytes(extent: [u32; 2]) -> usize {
    tiles::tile_scratch_bytes(extent) + MAX_DABS * 128 + MAX_STROKES * 64
}

#[derive(Clone, Copy, Debug)]
pub enum PaintTool {
    Brush { ink: [f32; 4] },
    Clone { offset: [f32; 2] },
    Eraser,
    Smudge,
}

#[derive(Clone, Copy, Debug)]
pub struct PaintStyle {
    pub tool: PaintTool,
    pub tip: Tip,
    pub opacity: f32,
    pub flow: f32,
    pub blend: PaintBlend,
}

#[derive(Debug)]
pub struct Stroke<'a> {
    pub style: PaintStyle,
    pub path: &'a [[f32; 2]],
}

#[derive(Clone, Copy, Debug)]
struct Dab {
    stroke: usize,
    center: [f32; 2],
    previous: [f32; 2],
}

struct PreparedPaint {
    dabs: Vec<Dab>,
    strokes: Vec<[u32; 2]>,
    tiles: PaintTiles,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PaintGpuPacket {
    pub settings: [[u32; 4]; 2],
    pub dabs: Vec<[[u32; 4]; 2]>,
    pub strokes: Vec<[[u32; 4]; 4]>,
    pub tile_ranges: Vec<[u32; 2]>,
    pub indices: Vec<u32>,
}

impl PaintGpuPacket {
    /// Whether the raster has no indexed stamps to draw.
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Whether a stroke requires access to previous paint samples for smudging.
    pub fn needs_smudge(&self) -> bool {
        self.strokes.iter().any(|stroke| stroke[2][0] == 3 && stroke[2][3] > 0)
    }

    /// Storage sizes in bytes for the five paint bindings.
    pub fn storage_sizes(&self) -> [u64; 5] {
        [
            self.strokes.len() as u64 * 64,
            self.dabs.len() as u64 * 32,
            self.tile_ranges.len() as u64 * 8,
            self.indices.len() as u64 * 4,
            if self.needs_smudge() {
                self.dabs.len() as u64 * 16
            } else {
                16
            },
        ]
    }

    /// Total transfer size of the packed stroke and tile records.
    pub fn upload_bytes(&self) -> u64 {
        self.storage_sizes().into_iter().sum::<u64>() + 32
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PaintRasterError {
    #[error("Paint expected a complete working raster and a bounded stroke list")]
    InvalidFrame,
    #[error("Paint stroke options are outside the admitted range")]
    InvalidStyle,
    #[error("Paint exceeded its per-frame stamp budget")]
    TooManyDabs,
    #[error("Paint could not expand the stroke path: {0:?}")]
    Brush(BrushError),
    #[error("Paint could not prepare the ordered tile index: {0:?}")]
    Tiles(TileError),
}

fn prepare(grid: PaintGrid, strokes: &[Stroke<'_>]) -> Result<PreparedPaint, PaintRasterError> {
    if strokes.len() > MAX_STROKES {
        return Err(PaintRasterError::InvalidFrame);
    }
    let mut dabs = Vec::new();
    let mut bounds = Vec::new();
    let mut ranges = Vec::with_capacity(strokes.len());
    let shoulder = 0.5 * grid.pixel_step[0].max(grid.pixel_step[1]);
    for (stroke, next) in strokes.iter().enumerate() {
        let PaintStyle { tip, tool, opacity, flow, .. } = next.style;
        if ![opacity, flow].into_iter().all(|number| (0.0..=1.0).contains(&number))
            || match tool {
                PaintTool::Brush { ink } => {
                    ink.iter().any(|value| !value.is_finite()) || !(0.0..=1.0).contains(&ink[3])
                }
                PaintTool::Clone { offset } => offset.iter().any(|value| !value.is_finite()),
                PaintTool::Eraser | PaintTool::Smudge => false,
            }
        {
            return Err(PaintRasterError::InvalidStyle);
        }
        let positions = stamp_centers(next.path, tip).map_err(PaintRasterError::Brush)?;
        let start = dabs.len() as u32;
        if positions.is_empty() || opacity == 0.0 || flow == 0.0 {
            ranges.push([start, 0]);
            continue;
        }
        if dabs.len() + positions.len() > MAX_DABS {
            return Err(PaintRasterError::TooManyDabs);
        }
        let smudge = matches!(tool, PaintTool::Smudge);
        for (ordinal, &center) in positions.iter().enumerate() {
            if ordinal == 0 && smudge {
                continue;
            }
            let previous = positions[ordinal.saturating_sub(1)];
            dabs.push(Dab { stroke, center, previous });
            bounds.push(StampBounds {
                center,
                support_radius: tip.diameter * 0.5 + shoulder,
            });
        }
        ranges.push([start, dabs.len() as u32 - start]);
    }
    let tiles = PaintTiles::for_grid(grid, &bounds).map_err(PaintRasterError::Tiles)?;
    Ok(PreparedPaint { dabs, strokes: ranges, tiles })
}

/// Pack the prepared stamps and spatial index into the GPU paint bindings.
pub fn pack_gpu(
    grid: PaintGrid,
    strokes: &[Stroke<'_>],
) -> Result<PaintGpuPacket, PaintRasterError> {
    let PreparedPaint { dabs, strokes: ranges, tiles } = prepare(grid, strokes)?;
    let settings = [
        [
            grid.pixel_step[0],
            grid.pixel_step[1],
            grid.origin[0],
            grid.origin[1],
        ]
        .map(f32::to_bits),
        [
            tiles.tile_extent[0],
            strokes.len() as u32,
            tiles::TILE_EDGE,
            0,
        ],
    ];
    let strokes = strokes
        .iter()
        .zip(ranges)
        .map(|(item, [start, count])| {
            let PaintStyle { tool, tip, opacity, flow, blend } = item.style;
            let (code, ink, offset) = match tool {
                PaintTool::Brush { ink } => (0, ink, [0.0; 2]),
                PaintTool::Clone { offset } => (1, [0.0; 4], offset),
                PaintTool::Eraser => (2, [0.0; 4], [0.0; 2]),
                PaintTool::Smudge => (3, [0.0; 4], [0.0; 2]),
            };
            [
                ink.map(f32::to_bits),
                [tip.diameter, tip.hardness, opacity, flow].map(f32::to_bits),
                [code, blend as u32, start, count],
                [offset[0], offset[1], 0.0, 0.0].map(f32::to_bits),
            ]
        })
        .collect();
    let dabs = dabs
        .iter()
        .map(|dab| {
            [
                [
                    dab.center[0],
                    dab.center[1],
                    dab.previous[0],
                    dab.previous[1],
                ]
                .map(f32::to_bits),
                [dab.stroke as u32, 0, 0, 0],
            ]
        })
        .collect();
    Ok(PaintGpuPacket {
        settings,
        dabs,
        strokes,
        tile_ranges: tiles.ranges,
        indices: tiles.stamp_indices,
    })
}

#[cfg(test)]
fn render(
    source: &[[f32; 4]],
    grid: PaintGrid,
    strokes: &[Stroke<'_>],
) -> Result<Vec<[f32; 4]>, PaintRasterError> {
    render_controlled(source, grid, strokes, &mut || Ok(()))
}

pub(super) fn render_controlled<E: From<PaintRasterError>>(
    source: &[[f32; 4]],
    grid: PaintGrid,
    strokes: &[Stroke<'_>],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    checkpoint()?;
    let [width, height] = grid.extent.map(|extent| extent as usize);
    let expected = width.checked_mul(height).ok_or(PaintRasterError::InvalidFrame)?;
    if expected != source.len() {
        return Err(PaintRasterError::InvalidFrame.into());
    }
    let PreparedPaint { dabs, strokes: ranges, tiles } = prepare(grid, strokes)?;
    if tiles.stamp_indices.is_empty() {
        return Ok(source.to_vec());
    }
    let input = source.iter().copied().map(associate).collect::<Vec<_>>();
    let mut pigments = vec![[0.0; 4]; dabs.len()];
    for (stroke, [start, count]) in strokes.iter().zip(ranges) {
        if count == 0 || !matches!(stroke.style.tool, PaintTool::Smudge) {
            continue;
        }
        let (start, stop) = (start as usize, (start + count) as usize);
        let mut carry = pickup(&input, grid, dabs[start].previous);
        for index in start..stop {
            let previous = pickup(&input, grid, dabs[index].previous);
            carry = std::array::from_fn(|c| carry[c] + (previous[c] - carry[c]) * 0.25);
            pigments[index] = carry;
        }
    }
    let mut output = source.to_vec();
    for (index, pixel) in output.iter_mut().enumerate() {
        if index.is_multiple_of(256) {
            checkpoint()?;
        }
        let raster_xy = [(index % width) as u32, (index / width) as u32];
        let mut value = input[index];
        let mut hit = false;
        let xy = raster_xy.map(|v| v as f32);
        let point: [f32; 2] = std::array::from_fn(|axis| {
            (xy[axis] + 0.5 + grid.origin[axis]) * grid.pixel_step[axis]
        });
        let indices = tiles.for_pixel(raster_xy);
        for group in indices.chunk_by(|&a, &b| dabs[a as usize].stroke == dabs[b as usize].stroke) {
            let style = strokes[dabs[group[0] as usize].stroke].style;
            let mut remaining = 1.0;
            let mut smudge_color = [0.0; 4];
            for &index in group {
                let dab = dabs[index as usize];
                let [x, y] = std::array::from_fn(|axis| point[axis] - dab.center[axis]);
                let weight = style.flow * style.tip.weight(x.hypot(y), grid.pixel_step);
                let addition = remaining * weight;
                remaining *= 1.0 - weight;
                if matches!(style.tool, PaintTool::Smudge) {
                    for (sum, channel) in smudge_color.iter_mut().zip(pigments[index as usize]) {
                        *sum += channel * addition;
                    }
                }
                if remaining == 0.0 {
                    break;
                }
            }
            let coverage = style.opacity * (1.0 - remaining);
            if coverage <= 0.0 {
                continue;
            }
            let next = match style.tool {
                PaintTool::Brush { ink } => {
                    apply_stroke(value, associate(ink), coverage, style.blend)
                }
                PaintTool::Clone { offset } => {
                    let fetch =
                        std::array::from_fn(|axis| xy[axis] + offset[axis] / grid.pixel_step[axis]);
                    apply_stroke(
                        value,
                        sample_clone(&input, grid.extent, fetch),
                        coverage,
                        style.blend,
                    )
                }
                PaintTool::Eraser => erase(value, coverage),
                PaintTool::Smudge => apply_stroke(
                    value,
                    smudge_color.map(|x| x / (1.0 - remaining)),
                    coverage,
                    style.blend,
                ),
            };
            hit |= next != value;
            value = next;
        }
        if hit {
            *pixel = straighten(value);
        }
    }
    Ok(output)
}

fn pickup(input: &[[f32; 4]], grid: PaintGrid, point: [f32; 2]) -> [f32; 4] {
    let xy =
        std::array::from_fn(|axis| point[axis] / grid.pixel_step[axis] - grid.origin[axis] - 0.5);
    sample_clone(input, grid.extent, xy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: PaintGrid = PaintGrid {
        extent: [7, 3],
        pixel_step: [1.0; 2],
        origin: [0.0; 2],
    };
    const CLEAR: [f32; 4] = [0.0; 4];
    const WHITE: [f32; 4] = [1.0; 4];
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

    fn style(tool: PaintTool) -> PaintStyle {
        PaintStyle {
            tool,
            tip: Tip {
                diameter: 3.0,
                hardness: 1.0,
                spacing_percent: 25.0,
                smoothing: 0.0,
            },
            opacity: 1.0,
            flow: 1.0,
            blend: PaintBlend::Normal,
        }
    }

    #[test]
    fn paint_and_eraser_in_authored_order_touch_only_the_given_raster() {
        let source = [CLEAR; 21];
        let path = [[3.5, 1.5]];
        let white = || Stroke {
            style: style(PaintTool::Brush { ink: WHITE }),
            path: &path,
        };
        let erase = || Stroke { style: style(PaintTool::Eraser), path: &path };
        let cleared = render(&source, GRID, &[white(), erase()]).unwrap();
        assert_eq!(cleared[10], CLEAR);
        let restored = render(&source, GRID, &[erase(), white()]).unwrap();
        assert_eq!(restored[10], WHITE);
        assert_eq!(restored[0], CLEAR);
    }

    #[test]
    fn clone_reads_an_independent_source_position_and_does_not_copy_hidden_rgb() {
        let mut source = [CLEAR; 21];
        source[7] = RED;
        source[8] = [2.0, 3.0, 4.0, 0.0];
        let path = [[4.5, 1.5]];
        let clone = Stroke {
            style: style(PaintTool::Clone { offset: [-3.5, 0.0] }),
            path: &path,
        };
        let result = render(&source, GRID, &[clone]).unwrap();
        assert_eq!(result[11], [1.0, 0.0, 0.0, 0.5]);
        assert_eq!(result[8], source[8]);
    }

    #[test]
    fn smudge_transports_a_visible_color_and_a_stationary_press_does_not_change_the_raster() {
        let mut source = [CLEAR; 21];
        source[8] = RED;
        let stationary = Stroke {
            style: style(PaintTool::Smudge),
            path: &[[1.5, 1.5]],
        };
        assert_eq!(render(&source, GRID, &[stationary]).unwrap(), source);
        let stroke = Stroke {
            style: style(PaintTool::Smudge),
            path: &[[1.5, 1.5], [5.5, 1.5]],
        };
        let result = render(&source, GRID, &[stroke]).unwrap();
        assert!(result[10][3] > 0.0 && result[10][0] >= 0.999);
        assert_eq!(result[0], CLEAR);
    }

    #[test]
    fn no_visible_strokes_preserve_pixels_including_hidden_color() {
        let source = [[2.0, 3.0, 4.0, 0.0]; 21];
        assert_eq!(render(&source, GRID, &[]).unwrap(), source);
        let mut settings = style(PaintTool::Brush { ink: WHITE });
        settings.flow = 0.0;
        let stroke = Stroke { style: settings, path: &[[1.5, 1.5], [4.5, 1.5]] };
        assert_eq!(render(&source, GRID, &[stroke]).unwrap(), source);
    }

    #[test]
    fn gpu_packet_preserves_stroke_order_and_smudge_predecessors() {
        let path = [[1.5, 1.5], [5.5, 1.5]];
        let entries = [
            Stroke {
                style: style(PaintTool::Brush { ink: WHITE }),
                path: &path[..1],
            },
            Stroke { style: style(PaintTool::Smudge), path: &path },
        ];
        let packet = pack_gpu(GRID, &entries).unwrap();
        assert_eq!(packet.settings[1], [1, 2, 32, 0]);
        assert_eq!(packet.dabs.len(), 7);
        assert_eq!(packet.strokes[0][2], [0, 0, 0, 1]);
        assert_eq!(packet.strokes[1][2], [3, 0, 1, 6]);
        assert_eq!(packet.dabs[1][0].map(f32::from_bits), [2.25, 1.5, 1.5, 1.5]);
        assert_eq!(packet.tile_ranges, [[0, 7]]);
        assert_eq!(packet.indices, [0, 1, 2, 3, 4, 5, 6]);
    }
}
