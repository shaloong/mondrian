//! Clip-local, full-frame deformation from ordered physical brush gestures.
mod author;
mod mesh;

use crate::{
    materialize_finite_coverage_controlled, EffectAlphaConsumer, EffectFloatExecutionError,
    EffectFloatFrame, EffectFloatFrameError, EffectFrameExtent, EffectProcessorControl,
    EffectRasterBounds, MaskEvaluation,
};
pub use author::{
    LiquifyBrush, LiquifyError, LiquifyStroke, LiquifyStrokes, LiquifyTool, Reconstruction,
};
use mondrian_core::ImageSampling;
use std::{
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Grid {
    source: EffectFrameExtent,
    stage: EffectRasterBounds,
    sampling: ImageSampling,
}
impl Grid {
    fn step(self) -> [f32; 2] {
        let [x, y] = self.sampling.render_scale().map(|r| r.to_f64() as f32);
        [
            self.sampling.sample_aspect_ratio().to_f64() as f32 / x,
            y.recip(),
        ]
    }
}

/// Offsets are in actual-grid pixel units. Zero tile pointers mean identity.
/// Other pointers are absolute word offsets to 32×32 pairs of Float32 values.
#[derive(Debug, PartialEq, Eq)]
pub struct LiquifyPacket {
    data: Vec<u32>,
    columns: usize,
}
impl LiquifyPacket {
    /// Borrow the packed displacement data in GPU upload order.
    pub fn words(&self) -> &[u32] {
        &self.data
    }
    /// Bytes transferred when the complete deformation packet is uploaded.
    pub fn upload_bytes(&self) -> u64 {
        self.data.len() as u64 * 4
    }
    fn offset(&self, [x, y]: [usize; 2]) -> [f32; 2] {
        let slot = self.data[(y / 32) * self.columns + x / 32] as usize;
        if slot == 0 {
            return [0.; 2];
        }
        let index = slot + 2 * ((y % 32) * 32 + x % 32);
        [
            f32::from_bits(self.data[index]),
            f32::from_bits(self.data[index + 1]),
        ]
    }
}

#[derive(Debug)]
pub struct LiquifyFrame {
    strokes: LiquifyStrokes,
    mask: Option<MaskEvaluation>,
    offset: [f32; 2],
    amount: f32,
    // Only the last materialization belongs to this immutable graph value.
    cached: Mutex<Option<(Grid, Arc<LiquifyPacket>)>>,
}

impl PartialEq for LiquifyFrame {
    fn eq(&self, other: &Self) -> bool {
        self.amount == other.amount
            && self.offset == other.offset
            && self.strokes == other.strokes
            && self.mask == other.mask
    }
}

impl Hash for LiquifyFrame {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let bits = |v: f32| if v == 0. { 0 } else { v.to_bits() };
        bits(self.amount).hash(state);
        self.offset.map(bits).hash(state);
        self.strokes.as_slice().len().hash(state);
        for s in self.strokes.as_slice() {
            let b = s.brush;
            b.tool.hash(state);
            b.reconstruction.hash(state);
            b.clone_offset.hash(state);
            b.clone_source.map(bits).hash(state);
            [b.diameter, b.pressure, b.jitter].map(bits).hash(state);
            s.normalized_path.len().hash(state);
            for p in &s.normalized_path {
                p.map(bits).hash(state);
            }
        }
        self.mask.is_some().hash(state);
        if let Some(m) = &self.mask {
            crate::graph::shape_variant_hash(&m.shape, state);
            [m.opacity, m.feather, m.expansion].map(bits).hash(state);
            m.invert.hash(state);
        }
    }
}

impl LiquifyFrame {
    /// Bind the authored strokes and optional mask with a validated displacement offset and
    /// strength.
    pub fn new(
        strokes: LiquifyStrokes,
        mask: Option<MaskEvaluation>,
        offset: [f32; 2],
        percent: f32,
    ) -> Result<Self, LiquifyError> {
        if !offset.into_iter().all(f32::is_finite) || !(0.0..=200.0).contains(&percent) {
            return Err(LiquifyError::InvalidGrid);
        }
        Ok(Self {
            strokes,
            mask,
            offset,
            amount: percent * 0.01,
            cached: Mutex::default(),
        })
    }
    /// Whether this frame leaves all source coordinates unchanged.
    pub fn is_identity(&self) -> bool {
        self.amount == 0.
            || self.strokes.as_slice().iter().all(|s| match s.brush.tool {
                LiquifyTool::Warp | LiquifyTool::Shift | LiquifyTool::Reflection => {
                    s.normalized_path.iter().all(|p| p == &s.normalized_path[0])
                }
                LiquifyTool::Reconstruct | LiquifyTool::Clone => true,
                _ => false,
            })
    }
    /// Estimate warp work from the frozen stroke field.
    pub fn estimated_cost(&self) -> u32 {
        15 + self.strokes.as_slice().len() as u32 * 2
    }
    pub(crate) fn scratch_bytes(&self, w: u32, h: u32) -> usize {
        let tiles = (w.div_ceil(32) as usize).saturating_mul(h.div_ceil(32) as usize);
        let pixels = (w as usize).saturating_mul(h as usize);
        // Include a possible clone snapshot, packed words, tile metadata, mask and dab edits.
        (tiles.min(16384) * (3 * 8192 + 128) + pixels.min(1024 * 1024) * 48).saturating_add(
            if self.mask.is_some() {
                pixels.saturating_mul(4)
            } else {
                0
            },
        )
    }

    fn packet<E: From<LiquifyError>>(
        &self,
        grid: Grid,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Arc<LiquifyPacket>, E> {
        checkpoint()?;
        let cache = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, value)) = cache.as_ref().filter(|(key, _)| *key == grid) {
            return Ok(value.clone());
        }
        drop(cache);
        let packet = Arc::new(mesh::build(self, grid, 128 * 1024 * 1024, checkpoint)?);
        *self.cached.lock().unwrap_or_else(|e| e.into_inner()) = Some((grid, packet.clone()));
        Ok(packet)
    }

    /// Approximate the forward mesh for Viewer decoration on a bounded proxy.
    /// It never replaces or invalidates the render packet.
    pub fn viewer_grid(
        &self,
        physical: [f32; 2],
        divisions: u32,
    ) -> Result<Vec<Vec<[f32; 2]>>, LiquifyError> {
        use mondrian_core::{Rational, SampleAspectRatio};
        if !(1..=48).contains(&divisions) || physical.iter().any(|v| !v.is_finite() || *v <= 0.) {
            return Err(LiquifyError::InvalidGrid);
        }
        let longest = physical[0].max(physical[1]);
        let dims = physical.map(|v| (v * (384. / longest).min(1.)).round().max(1.) as u32);
        let extent = EffectFrameExtent::new(dims[0], dims[1]);
        let rates = std::array::from_fn(|i| {
            Rational::new(dims[i] as i64, physical[i].round().max(1.) as i64)
        });
        let sampling = ImageSampling::new(SampleAspectRatio::SQUARE, rates)
            .map_err(|_| LiquifyError::InvalidGrid)?;
        let grid = Grid {
            source: extent,
            stage: EffectRasterBounds::from_extent(extent),
            sampling,
        };
        let packet = mesh::build(self, grid, 2 * 1024 * 1024, &mut || {
            Ok::<_, LiquifyError>(())
        })?;
        let project = |uv: [f32; 2]| {
            let mut p = uv;
            for _ in 0..4 {
                let index = std::array::from_fn(|i| {
                    ((p[i] * dims[i] as f32) as usize).min(dims[i] as usize - 1)
                });
                let offset = packet.offset(index);
                p = std::array::from_fn(|i| (uv[i] - offset[i] / dims[i] as f32).clamp(0., 1.));
            }
            p
        };
        let mut lines = Vec::new();
        for axis in 0..2 {
            let count = (physical[axis] / longest * divisions as f32).round().max(1.) as u32;
            for i in 1..count {
                lines.push(
                    (0..=96)
                        .map(|j| {
                            let mut uv = [j as f32 / 96.; 2];
                            uv[axis] = i as f32 / count as f32;
                            project(uv)
                        })
                        .collect(),
                );
            }
        }
        Ok(lines)
    }

    /// Build the GPU deformation packet at the requested grid and sampling.
    pub fn gpu_packet(
        &self,
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
    ) -> Result<Arc<LiquifyPacket>, LiquifyError> {
        self.packet(Grid { source, stage, sampling }, &mut || Ok(()))
    }

    pub(crate) fn render_cpu<E: From<LiquifyError>>(
        &self,
        pixels: &[[f32; 4]],
        source: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<[f32; 4]>, E> {
        let extent = [
            stage.extent().width() as usize,
            stage.extent().height() as usize,
        ];
        if extent[0].checked_mul(extent[1]) != Some(pixels.len()) {
            return Err(LiquifyError::InvalidGrid.into());
        }
        let mesh = self.packet(Grid { source, stage, sampling }, checkpoint)?;
        let mut out = Vec::with_capacity(pixels.len());
        for y in 0..extent[1] {
            checkpoint()?;
            for x in 0..extent[0] {
                let delta = mesh.offset([x, y]);
                out.push(if delta == [0.; 2] {
                    pixels[y * extent[0] + x]
                } else {
                    sample_associated_rgba(
                        pixels,
                        extent,
                        [x as f32 + delta[0], y as f32 + delta[1]],
                    )
                });
            }
        }
        Ok(out)
    }
}
pub(crate) fn execute_liquify_node(
    frame: EffectFloatFrame,
    source: EffectFrameExtent,
    liquify: &LiquifyFrame,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if frame.is_empty() || liquify.is_identity() {
        return Ok(frame);
    }
    let bounds = EffectRasterBounds::centered_on(source, frame.extent())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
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
    *frame.allocation_mut() = liquify.render_cpu(
        frame.pixels(),
        source,
        bounds,
        frame.sampling(),
        &mut checkpoint,
    )?;
    frame.view().validate_controlled(&mut checkpoint)?;
    Ok(frame)
}

fn sample_associated_rgba(image: &[[f32; 4]], extent: [usize; 2], p: [f32; 2]) -> [f32; 4] {
    let coordinate: [f32; 2] = std::array::from_fn(|i| p[i].clamp(0.0, (extent[i] - 1) as f32));
    let lo = coordinate.map(|value| value.floor() as usize);
    let hi: [usize; 2] = std::array::from_fn(|i| (lo[i] + 1).min(extent[i] - 1));
    let [tx, ty] = std::array::from_fn(|i| coordinate[i] - lo[i] as f32);
    let tap = |[x, y]: [usize; 2]| {
        let [r, g, b, a] = image[y * extent[0] + x];
        let a = a.clamp(0.0, 1.0);
        [r * a, g * a, b * a, a]
    };
    let [a, b, c, d] = [lo, [hi[0], lo[1]], [lo[0], hi[1]], hi].map(tap);
    let [r, g, b, alpha] = std::array::from_fn(|channel| {
        let top = a[channel] + (b[channel] - a[channel]) * tx;
        let bottom = c[channel] + (d[channel] - c[channel]) * tx;
        top + (bottom - top) * ty
    });
    if alpha <= 0.0 {
        [0.0; 4]
    } else {
        [r / alpha, g / alpha, b / alpha, alpha]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{Rational, SampleAspectRatio};

    fn warp() -> LiquifyStroke {
        LiquifyStroke {
            brush: LiquifyBrush {
                diameter: 12.,
                pressure: 100.,
                ..Default::default()
            },
            normalized_path: vec![[0.125, 0.5], [0.25, 0.5]],
        }
    }

    #[test]
    fn clone_copies_the_frozen_field_and_offset_moves_the_entire_mesh() {
        let extent = EffectFrameExtent::new(66, 33);
        let bounds = EffectRasterBounds::from_extent(extent);
        let clone = LiquifyStroke {
            brush: LiquifyBrush {
                tool: LiquifyTool::Clone,
                clone_source: [0.25, 0.5],
                ..warp().brush
            },
            normalized_path: vec![[0.75, 0.5]],
        };
        let strokes = LiquifyStrokes::try_from(vec![warp(), clone]).unwrap();
        let packet = |offset, amount| {
            LiquifyFrame::new(strokes.clone(), None, offset, amount)
                .unwrap()
                .gpu_packet(extent, bounds, ImageSampling::UNIT_SQUARE)
                .unwrap()
        };
        let original = packet([0.; 2], 100.);
        let moved = packet([4., 2.], 50.);
        let sample = original.offset([16, 16]);
        assert!(sample[0] < -1.);
        assert_eq!(sample, original.offset([49, 16]));
        assert!((moved.offset([53, 18])[0] - sample[0] * 0.5).abs() < 1e-5);
    }

    #[test]
    fn overlay_is_separate_from_sampling_cache_and_uses_the_deformation() {
        let frame = LiquifyFrame::new(
            LiquifyStrokes::try_from(vec![warp()]).unwrap(),
            None,
            [0.; 2],
            100.,
        )
        .unwrap();
        let extent = EffectFrameExtent::new(66, 33);
        let bounds = EffectRasterBounds::from_extent(extent);
        let packet = frame.gpu_packet(extent, bounds, ImageSampling::UNIT_SQUARE).unwrap();
        let lines = frame.viewer_grid([66., 33.], 12).unwrap();
        assert_eq!(lines.len(), 16);
        assert!(lines.iter().take(11).any(|l| l.iter().any(|p| p[0] != l[0][0])));
        assert!(Arc::ptr_eq(
            &packet,
            &frame.gpu_packet(extent, bounds, ImageSampling::UNIT_SQUARE).unwrap()
        ));
        let scaled =
            ImageSampling::new(SampleAspectRatio::SQUARE, [Rational::new(1, 2); 2]).unwrap();
        assert_ne!(packet, frame.gpu_packet(extent, bounds, scaled).unwrap());
    }

    #[test]
    fn associated_sampling_does_not_leak_hidden_colors() {
        let data = [[2., 0.5, 0., 0.5], [0., 20., 40., 0.]];
        assert_eq!(
            sample_associated_rgba(&data, [2, 1], [0.5, 0.]),
            [2., 0.5, 0., 0.25]
        );
        assert_eq!(sample_associated_rgba(&data, [2, 1], [4., 0.]), [0.; 4]);
    }
}
