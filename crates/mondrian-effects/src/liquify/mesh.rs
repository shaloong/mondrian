use super::*;
use std::collections::HashMap;
use std::sync::Arc;

const TILE_EDGE: usize = 32;
type Offset = [f32; 2];
type Tile = Arc<[Offset; TILE_EDGE * TILE_EDGE]>;

#[derive(Clone)]
struct Mesh {
    nodes: [usize; 2],
    step: [f32; 2],
    tiles: HashMap<[usize; 2], Tile>,
}

#[derive(Clone, Copy)]
enum Motion {
    Warp(Offset),
    Radial(f32),
    Twirl(f32),
    Turbulence { frequency: f32, phase: f32 },
    Reflect(Offset),
}

struct RebuildTarget {
    pivot: [f32; 2],
    offset: Offset,
    gradient: [Offset; 2],
}

impl RebuildTarget {
    fn at(&self, p: [f32; 2]) -> Offset {
        let displacement = std::array::from_fn::<_, 2, _>(|i| p[i] - self.pivot[i]);
        std::array::from_fn(|i| {
            self.offset[i]
                + self.gradient[0][i] * displacement[0]
                + self.gradient[1][i] * displacement[1]
        })
    }
}

#[derive(Clone, Copy)]
struct Dab {
    center: [f32; 2],
    radius: f32,
    motion: Motion,
    pressure: f32,
}

impl Dab {
    #[cfg(test)]
    fn inverse_step(self, p: [f32; 2]) -> Offset {
        self.inverse_step_with_freeze(p, 0.0)
    }

    fn inverse_step_with_freeze(self, p: [f32; 2], freeze: f32) -> Offset {
        let [x, y] = std::array::from_fn(|i| p[i] - self.center[i]);
        let falloff = (1.0 - (x * x + y * y) / (self.radius * self.radius)).max(0.0);
        let weight = self.pressure * falloff * falloff * (1.0 - freeze.clamp(0.0, 1.0));
        match self.motion {
            Motion::Warp(delta) => delta.map(|component| -component * weight),
            Motion::Radial(strength) => [x * strength * weight, y * strength * weight],
            Motion::Turbulence { frequency, phase } => {
                let a = (x + y) * frequency + phase;
                let b = (x - y) * frequency - phase * 1.3;
                let d = weight * self.radius * 0.18;
                [a.sin() * d, b.cos() * d]
            }
            Motion::Reflect(normal) => {
                let d = -2.0 * (normal[0] * x + normal[1] * y) * weight;
                normal.map(|v| v * d)
            }
            Motion::Twirl(angle) => {
                let (sin, cos) = (-angle * weight).sin_cos();
                [x * (cos - 1.0) - y * sin, x * sin + y * (cos - 1.0)]
            }
        }
    }
}

impl Mesh {
    fn new(extent: [usize; 2], physical_step: [f32; 2], spacing: usize) -> Self {
        let nodes = extent.map(|extent| (extent - 1).div_ceil(spacing) + 1);
        let step = physical_step.map(|step| step * spacing as f32);
        Self { nodes, step, tiles: HashMap::new() }
    }

    fn tile_address([x, y]: [usize; 2]) -> ([usize; 2], usize) {
        (
            [x / TILE_EDGE, y / TILE_EDGE],
            (y % TILE_EDGE) * TILE_EDGE + x % TILE_EDGE,
        )
    }

    fn offset(&self, xy: [usize; 2]) -> Offset {
        let (tile, offset) = Self::tile_address(xy);
        self.tiles.get(&tile).map_or([0.0; 2], |pixels| pixels[offset])
    }

    fn sample(&self, p: [f32; 2]) -> Offset {
        let xy: [f32; 2] =
            std::array::from_fn(|i| (p[i] / self.step[i]).clamp(0.0, (self.nodes[i] - 1) as f32));
        let lo = xy.map(|point| point.floor() as usize);
        let hi: [usize; 2] = std::array::from_fn(|i| (lo[i] + 1).min(self.nodes[i] - 1));
        let [tx, ty] = std::array::from_fn(|i| xy[i] - lo[i] as f32);
        let corners = [lo, [hi[0], lo[1]], [lo[0], hi[1]], hi];
        let lo_tile = lo.map(|index| index / TILE_EDGE);
        let hi_tile = hi.map(|index| index / TILE_EDGE);
        let [a, b, c, d] = if lo_tile == hi_tile {
            let Some(tile) = self.tiles.get(&lo_tile) else {
                return [0.0; 2];
            };
            corners.map(|xy| tile[Self::tile_address(xy).1])
        } else {
            corners.map(|xy| self.offset(xy))
        };
        std::array::from_fn(|i| {
            let low = a[i] + (b[i] - a[i]) * tx;
            let high = c[i] + (d[i] - c[i]) * tx;
            low + (high - low) * ty
        })
    }

    #[cfg(test)]
    fn push(&mut self, brush: Dab, pending: &mut Vec<([usize; 2], Offset)>) {
        self.push_with_freeze(brush, pending, |_| 0.0);
    }

    fn push_with_freeze(
        &mut self,
        brush: Dab,
        pending: &mut Vec<([usize; 2], Offset)>,
        freeze: impl Fn([f32; 2]) -> f32,
    ) {
        self.edit_near(brush.center, brush.radius, pending, |mesh, p| {
            let delta = brush.inverse_step_with_freeze(p, freeze(p));
            if delta == [0.0; 2] {
                return None;
            }
            let previous = mesh.sample(std::array::from_fn(|i| p[i] + delta[i]));
            Some(std::array::from_fn(|i| delta[i] + previous[i]))
        });
    }

    fn rebuild_target(&self, pivot: [f32; 2], mode: Reconstruction) -> RebuildTarget {
        let offset = match mode {
            Reconstruction::Revert => [0.0; 2],
            _ => self.sample(pivot),
        };
        let gradient = match mode {
            Reconstruction::Revert | Reconstruction::Displace => [[0.0; 2]; 2],
            Reconstruction::Similarity | Reconstruction::Affine => {
                let columns: [Offset; 2] = std::array::from_fn(|axis| {
                    let (mut lo, mut hi) = (pivot, pivot);
                    lo[axis] -= self.step[axis];
                    hi[axis] += self.step[axis];
                    let (lo, hi) = (self.sample(lo), self.sample(hi));
                    std::array::from_fn(|i| (hi[i] - lo[i]) / (2.0 * self.step[axis]))
                });
                if matches!(mode, Reconstruction::Affine) {
                    columns
                } else {
                    let a = (columns[0][0] + columns[1][1]) * 0.5;
                    let b = (columns[0][1] - columns[1][0]) * 0.5;
                    [[a, b], [-b, a]]
                }
            }
        };
        RebuildTarget { pivot, offset, gradient }
    }

    fn reconstruct(
        &mut self,
        center: [f32; 2],
        radius: f32,
        pressure: f32,
        target: &RebuildTarget,
        freeze: impl Fn(Offset) -> f32,
        pending: &mut Vec<([usize; 2], Offset)>,
    ) {
        self.edit_near(center, radius, pending, |mesh, p| {
            let [x, y] = std::array::from_fn(|i| (p[i] - center[i]) / radius);
            let falloff = (1.0 - x * x - y * y).max(0.0);
            if falloff == 0.0 {
                return None;
            }
            let previous = mesh.sample(p);
            let next = target.at(p);
            let weight = pressure * falloff * falloff * (1.0 - freeze(p));
            Some(std::array::from_fn(|i| {
                previous[i] + (next[i] - previous[i]) * weight
            }))
        });
    }

    fn edit_near(
        &mut self,
        center: [f32; 2],
        radius: f32,
        pending: &mut Vec<([usize; 2], Offset)>,
        update: impl Fn(&Self, [f32; 2]) -> Option<Offset>,
    ) {
        let bounds = |i: usize, direction: f32| {
            ((center[i] + direction * radius) / self.step[i]).clamp(0.0, (self.nodes[i] - 1) as f32)
        };
        let lo: [usize; 2] = std::array::from_fn(|i| bounds(i, -1.0).floor() as usize);
        let hi: [usize; 2] = std::array::from_fn(|i| bounds(i, 1.0).ceil() as usize);
        pending.clear();
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let xy = [x, y];
                let p = std::array::from_fn(|i| xy[i] as f32 * self.step[i]);
                if let Some(value) = update(self, p) {
                    pending.push((xy, value));
                }
            }
        }
        for &(xy, value) in pending.iter() {
            let (tile, offset) = Self::tile_address(xy);
            let tile = self
                .tiles
                .entry(tile)
                .or_insert_with(|| Arc::new([[0.0; 2]; TILE_EDGE * TILE_EDGE]));
            Arc::make_mut(tile)[offset] = value;
        }
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> usize {
        self.tiles.len() * TILE_EDGE * TILE_EDGE * std::mem::size_of::<Offset>()
    }

    fn pack(&self, amount: f32) -> LiquifyPacket {
        let [columns, rows] = self.nodes.map(|n| n.div_ceil(TILE_EDGE));
        let count = columns * rows;
        let mut data = Vec::with_capacity(count + self.tiles.len() * TILE_EDGE * TILE_EDGE * 2);
        data.resize(count, 0u32);
        for ordinal in 0..count {
            if let Some(tile) = self.tiles.get(&[ordinal % columns, ordinal / columns]) {
                data[ordinal] = data.len() as u32;
                for &[dx, dy] in tile.iter() {
                    data.push((dx * amount / self.step[0]).to_bits());
                    data.push((dy * amount / self.step[1]).to_bits());
                }
            }
        }
        LiquifyPacket { data, columns }
    }
}

pub(super) fn build<E: From<LiquifyError>>(
    frame: &LiquifyFrame,
    grid: Grid,
    mut remaining: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<LiquifyPacket, E> {
    let source = grid.source;
    let size = [source.width() as usize, source.height() as usize];
    let extent = grid.stage.extent();
    let nodes = [extent.width() as usize, extent.height() as usize];
    let step = grid.step();
    let origin = grid.stage.origin_half_pixels().map(|v| v as f32 * 0.5);
    if nodes.contains(&0) || size.contains(&0) || step.iter().any(|s| !s.is_finite() || *s <= 0.) {
        return Err(LiquifyError::InvalidGrid.into());
    }
    let [cols, rows] = nodes.map(|n| n.div_ceil(TILE_EDGE));
    if cols.saturating_mul(rows) > 65_536 {
        return Err(LiquifyError::Budget.into());
    }
    let mut mesh = Mesh::new(nodes, step, 1);
    let alpha = if let Some(mask) = &frame.mask {
        use crate::mask_raster::ControlledMaskRasterError;
        let flatten = |failure| match failure {
            ControlledMaskRasterError::Checkpoint(e) => e,
            ControlledMaskRasterError::Raster(e) => E::from(LiquifyError::Mask(e)),
        };
        if size[0].saturating_mul(size[1]) > 64 * 1024 * 1024 {
            return Err(LiquifyError::Budget.into());
        }
        let raster = crate::PreparedMaskRaster::prepare_controlled(
            &mask.shape,
            source,
            mask.feather,
            mask.expansion,
            1.,
            checkpoint,
        )
        .map_err(flatten)?;
        let values = raster
            .rasterize_alpha_controlled(source.full_frame_roi(), checkpoint)
            .map_err(flatten)?;
        Some((values, mask.invert, mask.opacity.clamp(0., 1.)))
    } else {
        None
    };
    let freeze = |p: Offset| {
        let Some((values, invert, opacity)) = &alpha else {
            return 0.;
        };
        let xy: Offset = std::array::from_fn(|i| p[i] / step[i] + origin[i]);
        let a = if xy.iter().zip(size).any(|(&v, max)| v < -0.5 || v >= max as f32 - 0.5) {
            0.
        } else {
            let [x, y] = xy.map(|v| v.round().max(0.) as usize);
            values[y * size[0] + x]
        };
        if *invert {
            (1. - a) * opacity
        } else {
            a * opacity
        }
    };
    // Translate the entire field in physical space before rasterization, so even
    // fractional offsets are evaluated at pixel centers. Freeze stays Clip-local.
    let physical = |p: Offset| -> Offset {
        std::array::from_fn(|i| {
            (p[i] * size[i] as f32 - origin[i] - 0.5) * step[i] + frame.offset[i]
        })
    };
    let mut pending = Vec::new();
    for (ordinal, stroke) in frame.strokes.as_slice().iter().enumerate() {
        checkpoint()?;
        let b = stroke.brush;
        let radius = b.diameter * 0.5;
        let pressure = b.pressure * 0.01;
        let path = stroke.normalized_path.iter().copied().map(physical).collect::<Vec<_>>();
        let centers =
            crate::paint::spaced_path(&path, (f64::from(b.diameter) * 0.125).max(0.5), 0.)
                .map_err(|_| LiquifyError::Budget)?;
        let first = centers[0];
        let clone_origin = physical(b.clone_source);
        let source_mesh = (b.tool == LiquifyTool::Clone).then(|| mesh.clone());
        let reference = (b.tool == LiquifyTool::Reconstruct)
            .then(|| mesh.rebuild_target(first, b.reconstruction));
        let [w, h] = std::array::from_fn(|i| {
            (b.diameter / step[i] + 3.).ceil().min(nodes[i] as f32) as usize
        });
        let area = w.saturating_mul(h);
        if area > 1024 * 1024 {
            return Err(LiquifyError::Budget.into());
        }
        let mut previous = first;
        for (index, center) in centers.into_iter().enumerate() {
            checkpoint()?;
            if mesh.tiles.len() > 16_384 {
                return Err(LiquifyError::Budget.into());
            }
            remaining = remaining.checked_sub(area).ok_or(LiquifyError::Budget)?;
            let [dx, dy] = std::array::from_fn(|i| center[i] - previous[i]);
            previous = center;
            let length = dx.hypot(dy);
            let motion = match b.tool {
                LiquifyTool::Warp | LiquifyTool::Shift | LiquifyTool::Reflection
                    if length == 0. =>
                {
                    continue
                }
                LiquifyTool::Warp => Motion::Warp([dx, dy]),
                LiquifyTool::Shift => Motion::Warp([-dy, dx]),
                LiquifyTool::Reflection => Motion::Reflect([-dy / length, dx / length]),
                LiquifyTool::Pucker => Motion::Radial(0.4),
                LiquifyTool::Bloat => Motion::Radial(-0.4),
                LiquifyTool::TwirlClockwise => Motion::Twirl(0.35),
                LiquifyTool::TwirlCounterclockwise => Motion::Twirl(-0.35),
                LiquifyTool::Turbulence => Motion::Turbulence {
                    frequency: (1. + b.jitter * 0.12) / radius,
                    phase: ordinal as f32 * 3.17 + index as f32 * 0.47,
                },
                LiquifyTool::Clone => {
                    let source_mesh = source_mesh.as_ref().expect("clone snapshot");
                    let anchor = if b.clone_offset { first } else { center };
                    mesh.edit_near(center, radius, &mut pending, |mesh, p| {
                        let [x, y] = std::array::from_fn(|i| (p[i] - center[i]) / radius);
                        let weight =
                            (1. - x * x - y * y).max(0.).powi(2) * pressure * (1. - freeze(p));
                        if weight == 0. {
                            return None;
                        }
                        let dst = mesh.sample(p);
                        let src = source_mesh
                            .sample(std::array::from_fn(|i| p[i] - anchor[i] + clone_origin[i]));
                        Some(std::array::from_fn(|i| dst[i] + (src[i] - dst[i]) * weight))
                    });
                    continue;
                }
                LiquifyTool::Reconstruct => {
                    mesh.reconstruct(
                        center,
                        radius,
                        pressure,
                        reference.as_ref().expect("reconstruction reference"),
                        freeze,
                        &mut pending,
                    );
                    continue;
                }
            };
            mesh.push_with_freeze(
                Dab { center, radius, pressure, motion },
                &mut pending,
                freeze,
            );
        }
    }
    checkpoint()?;
    if mesh.tiles.len() > 16_384 {
        return Err(LiquifyError::Budget.into());
    }
    Ok(mesh.pack(frame.amount))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn samples_cross_a_sparse_tile_seam_and_respect_anisotropic_pixels() {
        let mut mesh = Mesh::new([256, 256], [1.25, 0.75], 1);
        let brush = Dab {
            center: [39.25, 24.5],
            radius: 7.0,
            motion: Motion::Warp([1.0, 0.0]),
            pressure: 1.0,
        };
        mesh.push(brush, &mut Vec::new());
        assert_eq!(mesh.allocated_bytes(), 4 * 8192);
        for index in [[31, 32], [32, 32], [250, 250]] {
            let p = [index[0] as f32 * 1.25, index[1] as f32 * 0.75];
            assert_eq!(mesh.sample(p), brush.inverse_step(p));
        }
    }

    #[test]
    fn overlapping_dabs_compose_in_brush_order() {
        let first = Dab {
            center: [49.0, 50.0],
            radius: 8.0,
            motion: Motion::Warp([1.5, 0.0]),
            pressure: 0.8,
        };
        let second = Dab {
            center: [52.0, 50.0],
            radius: 8.0,
            motion: Motion::Warp([0.0, 1.5]),
            pressure: 0.8,
        };
        let render = |stamps| {
            let mut mesh = Mesh::new([128, 128], [1.0; 2], 1);
            let mut pending = Vec::new();
            for stamp in stamps {
                mesh.push(stamp, &mut pending);
            }
            mesh.sample([49.0, 50.0])
        };
        assert_ne!(render([first, second]), render([second, first]));
    }

    #[test]
    fn preview_append_only_copies_touched_tiles_and_packet_matches_lattice() {
        let mut mesh = Mesh::new([128, 128], [1.0; 2], 1);
        let mut pending = Vec::new();
        let first = Dab {
            center: [15.0, 15.0],
            radius: 9.0,
            motion: Motion::Warp([2.0, 1.0]),
            pressure: 0.6,
        };
        let second = Dab { center: [112.0, 112.0], ..first };
        mesh.push(first, &mut pending);
        mesh.push(second, &mut pending);
        let snapshot = mesh.clone();
        mesh.push(second, &mut pending);
        assert!(Arc::ptr_eq(&snapshot.tiles[&[0, 0]], &mesh.tiles[&[0, 0]]));
        assert!(!Arc::ptr_eq(&snapshot.tiles[&[3, 3]], &mesh.tiles[&[3, 3]]));
        assert_ne!(snapshot.offset([112, 112]), mesh.offset([112, 112]));
        let packet = mesh.pack(1.0);
        assert_eq!(
            packet.data[..16].iter().filter(|&&tile| tile != 0).count(),
            2
        );
        for y in 0..128 {
            for x in 0..128 {
                assert_eq!(packet.offset([x, y]), mesh.offset([x, y]));
            }
        }
    }

    #[test]
    fn radial_and_twirl_dabs_keep_the_center_and_outer_boundary_fixed() {
        let center = [32.0; 2];
        let edge = [40.0, 32.0];
        let interior = [36.0, 32.0];
        for (motion, expected_signs) in [
            (Motion::Radial(-0.3), [-1.0, 0.0]),
            (Motion::Radial(0.3), [1.0, 0.0]),
            (Motion::Twirl(0.6), [-1.0, -1.0]),
            (Motion::Twirl(-0.6), [-1.0, 1.0]),
        ] {
            let dab = Dab { center, radius: 8.0, motion, pressure: 1.0 };
            assert_eq!(dab.inverse_step(center), [0.0; 2]);
            assert_eq!(dab.inverse_step(edge), [0.0; 2]);
            assert_eq!(
                dab.inverse_step(interior).map(|value| if value == 0.0 {
                    0.0
                } else {
                    value.signum()
                }),
                expected_signs,
            );
        }
    }

    #[test]
    fn freeze_preserves_full_coverage_and_interpolates_partial_coverage() {
        let mut mesh = Mesh::new([128, 128], [1.0; 2], 1);
        let dab = Dab {
            center: [50.0; 2],
            radius: 12.0,
            motion: Motion::Warp([2.0, 1.0]),
            pressure: 1.0,
        };
        mesh.push_with_freeze(
            dab,
            &mut Vec::new(),
            |[x, _]| {
                if x <= 50.0 {
                    1.0
                } else {
                    0.5
                }
            },
        );
        assert_eq!(mesh.sample([50.0; 2]), [0.0; 2]);
        assert_eq!(
            mesh.sample([54.0, 50.0]),
            dab.inverse_step([54.0, 50.0]).map(|v| v * 0.5)
        );
    }

    #[test]
    fn reconstruction_freezes_the_anchor_and_recovers_four_reference_fields() {
        let mut original = Mesh::new([128, 128], [1.0; 2], 1);
        let mut pending = Vec::new();
        original.push(
            Dab {
                center: [50.0; 2],
                radius: 12.0,
                motion: Motion::Warp([4.0, 3.0]),
                pressure: 1.0,
            },
            &mut pending,
        );
        let pivot = [56.0, 52.0];
        let center = [59.0, 56.0];
        let mut samples = Vec::new();
        let modes = [
            Reconstruction::Revert,
            Reconstruction::Displace,
            Reconstruction::Similarity,
            Reconstruction::Affine,
        ];
        for mode in modes {
            let target = original.rebuild_target(pivot, mode);
            let mut mesh = original.clone();
            mesh.reconstruct(center, 6.0, 1.0, &target, |_| 0., &mut pending);
            let value = mesh.sample(center);
            assert!(value.into_iter().zip(target.at(center)).all(|(a, b)| (a - b).abs() < 1.0e-6));
            assert_eq!(mesh.sample([20.0; 2]), original.sample([20.0; 2]));
            samples.push(value);
        }
        assert_eq!(samples[0], [0.0; 2]);
        assert_eq!(samples[1], original.sample(pivot));
        assert_ne!(samples[2], samples[3]);
    }
}
