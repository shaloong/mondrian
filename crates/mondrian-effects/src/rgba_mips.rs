//! Shared associated-color area pyramid for Light Rays and Camera Lens Blur.

use crate::{EffectFloatFrameError, EffectFrameExtent, BILINEAR_TAPS, PIXEL_CENTRE};

#[derive(Debug)]
struct Level {
    size: [usize; 2],
    pixels: Vec<[f32; 4]>,
}

#[derive(Debug, Clone, Copy)]
pub enum MipEdge {
    /// Repeat the nearest edge sample at every level.
    Clamp,
    /// Out-of-bounds bilinear contributions are black with zero coverage.
    Transparent,
    /// Transparent beyond the normalized image, clamped bilinear inside.
    /// This is the current Light Rays emitter behavior.
    TransparentOutside,
}

#[derive(Debug)]
pub struct RgbaMipPyramid {
    levels: Vec<Level>,
}

/// Count the mip levels from the base extent through the coarsest level.
pub fn level_count(extent: EffectFrameExtent) -> u32 {
    if extent.is_empty() {
        1
    } else {
        extent.width().max(extent.height()).ilog2() + 1
    }
}

/// Count texels across the requested levels of the RGBA pyramid.
pub fn pixel_count(extent: EffectFrameExtent, levels: u32) -> u64 {
    if extent.is_empty() {
        return 0;
    }
    let size = [extent.width(), extent.height()];
    (0..levels.min(level_count(extent))).fold(0u64, |sum, level| {
        let [w, h] = size.map(|axis| u64::from((axis >> level).max(1)));
        sum.saturating_add(w * h)
    })
}

/// Estimate peak resident bytes of the selected Float32 RGBA levels.
pub fn peak_bytes(extent: EffectFrameExtent, levels: u32) -> usize {
    let levels = levels.clamp(1, level_count(extent));
    usize::try_from(pixel_count(extent, levels).saturating_mul(16))
        .unwrap_or(usize::MAX)
        .saturating_add(levels as usize * std::mem::size_of::<Level>())
}

impl RgbaMipPyramid {
    /// Build the requested levels, propagating allocation and checkpoint failures.
    pub fn prepare<E: From<EffectFloatFrameError>>(
        extent: EffectFrameExtent,
        level_limit: u32,
        mut associate: impl FnMut([usize; 2]) -> [f32; 4],
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        let count = level_limit.clamp(1, level_count(extent)) as usize;
        let mut levels = Vec::new();
        levels.try_reserve_exact(count).map_err(|_| {
            EffectFloatFrameError::AllocationUnavailable {
                required_bytes: count * std::mem::size_of::<Level>(),
            }
        })?;
        let mut size = [extent.width() as usize, extent.height() as usize];
        let mut base = reserve(size)?;
        for y in 0..size[1] {
            checkpoint()?;
            for x in 0..size[0] {
                base.push(associate([x, y]));
            }
        }
        levels.push(Level { size, pixels: base });
        for _ in 1..count {
            size = size.map(|axis| (axis / 2).max(1));
            let source = levels.last().expect("the base level is available");
            let mut pixels = reserve(size)?;
            for y in 0..size[1] {
                checkpoint()?;
                for x in 0..size[0] {
                    pixels.push(area_average(source, size, [x, y]));
                }
            }
            levels.push(Level { size, pixels });
        }
        Ok(Self { levels })
    }

    /// Borrow the full-resolution texels before downsampling.
    pub fn base(&self) -> &[[f32; 4]] {
        &self.levels[0].pixels
    }

    /// Sample normalized coordinates at a chosen level of detail using the requested edge policy.
    pub fn sample(&self, uv: [f32; 2], lod: f32, edge: MipEdge) -> [f32; 4] {
        if !uv.into_iter().all(f32::is_finite)
            || (matches!(edge, MipEdge::TransparentOutside)
                && uv.into_iter().any(|value| !(0.0..=1.0).contains(&value)))
        {
            return [0.0; 4];
        }
        let level = lod.clamp(0.0, (self.levels.len() - 1) as f32);
        let index = level.floor() as usize;
        let blend = level - index as f32;
        let start = self.levels[index].sample(uv, edge);
        if blend == 0.0 {
            return start;
        }
        let end = self.levels[index + 1].sample(uv, edge);
        std::array::from_fn(|c| start[c] * (1.0 - blend) + end[c] * blend)
    }

    /// Keep a disabled blur axis on its exact pixel row or column.
    pub(crate) fn sample_base_pixels(&self, center: [f32; 2], edge: MipEdge) -> [f32; 4] {
        self.levels[0].sample_center(center, edge)
    }
}

impl Level {
    fn sample(&self, uv: [f32; 2], edge: MipEdge) -> [f32; 4] {
        self.sample_center(std::array::from_fn(|i| uv[i] * self.size[i] as f32), edge)
    }

    fn sample_center(&self, center: [f32; 2], edge: MipEdge) -> [f32; 4] {
        if self.pixels.is_empty() {
            return [0.0; 4];
        }
        let repeat = !matches!(edge, MipEdge::Transparent);
        let [x, y] = std::array::from_fn(|axis| {
            let position = center[axis] - PIXEL_CENTRE;
            if repeat {
                position.clamp(0.0, (self.size[axis] - 1) as f32)
            } else {
                position
            }
        });
        let mut out = [0.0; 4];
        if !repeat
            && (x <= -1.0 || y <= -1.0 || x >= self.size[0] as f32 || y >= self.size[1] as f32)
        {
            return out;
        }
        let [base_x, base_y] = [x.floor(), y.floor()];
        let [u, v] = [x - base_x, y - base_y];
        let weights = [(1.0 - u) * (1.0 - v), u * (1.0 - v), (1.0 - u) * v, u * v];
        for ([dx, dy], weight) in BILINEAR_TAPS.into_iter().zip(weights) {
            let [x, y] = [base_x as i64 + i64::from(dx), base_y as i64 + i64::from(dy)];
            let [width, height] = self.size.map(|axis| axis as i64);
            let [x, y] = if repeat {
                [x.clamp(0, width - 1), y.clamp(0, height - 1)]
            } else if x < 0 || x >= width || y < 0 || y >= height {
                continue;
            } else {
                [x, y]
            };
            for (component, source) in
                out.iter_mut().zip(self.pixels[y as usize * self.size[0] + x as usize])
            {
                *component += source * weight;
            }
        }
        out
    }
}

fn reserve(size: [usize; 2]) -> Result<Vec<[f32; 4]>, EffectFloatFrameError> {
    let pixels = size[0].checked_mul(size[1]).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let required_bytes = pixels.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(pixels)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    Ok(buffer)
}

fn area_average(level: &Level, output: [usize; 2], pixel: [usize; 2]) -> [f32; 4] {
    let [sx, sy] = std::array::from_fn(|axis| level.size[axis] as f32 / output[axis] as f32);
    let [x1, y1] = [pixel[0] as f32 * sx, pixel[1] as f32 * sy];
    let [x2, y2] = [(pixel[0] + 1) as f32 * sx, (pixel[1] + 1) as f32 * sy];
    let mut result = [0.0; 4];
    for y in (y1.floor() as usize)..(y2.ceil() as usize).min(level.size[1]) {
        let dy = y2.min(y as f32 + 1.0) - y1.max(y as f32);
        for x in (x1.floor() as usize)..(x2.ceil() as usize).min(level.size[0]) {
            let dx = x2.min(x as f32 + 1.0) - x1.max(x as f32);
            let weight = (dx / sx) * (dy / sy);
            for (component, source) in result.iter_mut().zip(level.pixels[y * level.size[0] + x]) {
                *component += source * weight;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_preserves_odd_edges_and_one_dimension_charge() {
        let extent = EffectFrameExtent::new(5, 1);
        let pyramid = RgbaMipPyramid::prepare(
            extent,
            level_count(extent),
            |[x, _]| [if x == 4 { 1.0 } else { 0.0 }; 4],
            &mut || Ok::<_, EffectFloatFrameError>(()),
        )
        .unwrap();
        assert_eq!(pixel_count(extent, level_count(extent)), 8);
        assert_eq!(pyramid.base()[4], [1.0; 4]);
        assert_eq!(pyramid.sample([0.5; 2], 2.0, MipEdge::Clamp), [0.2; 4]);
    }

    #[test]
    fn transparent_bilinear_retains_only_the_in_bounds_taps() {
        let pyramid =
            RgbaMipPyramid::prepare(EffectFrameExtent::new(1, 1), 1, |_| [1.0; 4], &mut || {
                Ok::<_, EffectFloatFrameError>(())
            })
            .unwrap();
        assert_eq!(
            pyramid.sample([0.0, 0.5], 0.0, MipEdge::Transparent),
            [0.5; 4]
        );
        assert_eq!(
            pyramid.sample([0.0, 0.5], 0.0, MipEdge::TransparentOutside),
            [1.0; 4]
        );
        assert_eq!(
            pyramid.sample([-0.25, 0.5], 0.0, MipEdge::TransparentOutside),
            [0.0; 4]
        );
    }
}
