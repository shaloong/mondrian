//! Projected source extraction and area-average pyramid for Light Rays.

use crate::{EffectFloatFrameError, EffectFloatFrameView, PIXEL_CENTRE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysSource {
    BrightRegions,
    Edges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysAlpha {
    Usual,
    MasksSources,
    MasksSourcesAndOutput,
    IsSource,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysSourceControls {
    pub source: LightRaysSource,
    pub alpha: LightRaysAlpha,
    pub threshold: f32,
    pub alpha_threshold: f32,
    pub luminance: [f32; 3],
}

impl LightRaysSourceControls {
    pub fn cells(self) -> [[f32; 4]; 2] {
        [
            [
                self.threshold,
                self.alpha_threshold,
                self.source as u32 as f32,
                self.alpha as u32 as f32,
            ],
            [self.luminance[0], self.luminance[1], self.luminance[2], 0.0],
        ]
    }

    fn luma(self, pixel: [f32; 4]) -> f32 {
        let [r, g, b, a] = pixel;
        let [lr, lg, lb] = self.luminance;
        let weighted = (r.max(0.0) * lr + g.max(0.0) * lg) + b.max(0.0) * lb;
        weighted.clamp(0.0, f32::MAX) * a
    }

    fn pixel(
        self,
        input: EffectFloatFrameView<'_>,
        [x, y]: [usize; 2],
        physical_step: [f32; 2],
    ) -> [f32; 4] {
        let width = input.extent().width() as usize;
        let height = input.extent().height() as usize;
        let pixels = input.pixels();
        let pixel = pixels[y * width + x];
        let [r, g, b, a] = pixel;
        if a <= 0.0 {
            return [0.0; 4];
        }
        let alpha = above_threshold(a, self.alpha_threshold);
        if self.alpha == LightRaysAlpha::IsSource {
            return [alpha; 4];
        }
        let mask = match self.alpha {
            LightRaysAlpha::MasksSources | LightRaysAlpha::MasksSourcesAndOutput => alpha,
            LightRaysAlpha::Usual | LightRaysAlpha::IsSource => 1.0,
        };
        if mask == 0.0 {
            return [0.0; 4];
        }
        let value = match self.source {
            LightRaysSource::BrightRegions => self.luma(pixel),
            LightRaysSource::Edges => {
                let left = self.luma(pixels[y * width + x.saturating_sub(1)]);
                let right = self.luma(pixels[y * width + (x + 1).min(width - 1)]);
                let top = self.luma(pixels[y.saturating_sub(1) * width + x]);
                let bottom = self.luma(pixels[(y + 1).min(height - 1) * width + x]);
                let dx = (right - left).abs() / (2.0 * physical_step[0]);
                let dy = (bottom - top).abs() / (2.0 * physical_step[1]);
                // A bounded L1 derivative matches scalar and shader evaluation
                // even when the scene-linear input has high dynamic range.
                (dx + dy).min(f32::MAX)
            }
        };
        let weight = if value > self.threshold {
            (1.0 - self.threshold / value) * a * mask
        } else {
            0.0
        };
        [
            r.max(0.0) * weight,
            g.max(0.0) * weight,
            b.max(0.0) * weight,
            weight,
        ]
    }
}

fn above_threshold(input: f32, threshold: f32) -> f32 {
    if input <= threshold {
        0.0
    } else {
        (input - threshold) / (1.0 - threshold)
    }
}

#[derive(Debug)]
pub struct LightRaysSourcePyramid {
    levels: Vec<([usize; 2], Vec<[f32; 4]>)>,
}

impl LightRaysSourcePyramid {
    pub fn prepare<E: From<EffectFloatFrameError>>(
        input: EffectFloatFrameView<'_>,
        controls: LightRaysSourceControls,
        physical_step: [f32; 2],
        level_count: u32,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut size = [
            input.extent().width() as usize,
            input.extent().height() as usize,
        ];
        let mut base = reserve(input.pixels().len())?;
        for y in 0..size[1] {
            checkpoint()?;
            for x in 0..size[0] {
                base.push(controls.pixel(input, [x, y], physical_step));
            }
        }
        let mut levels = Vec::new();
        levels.try_reserve_exact(level_count as usize).map_err(|_| {
            EffectFloatFrameError::AllocationUnavailable {
                required_bytes: level_count as usize
                    * std::mem::size_of::<([usize; 2], Vec<[f32; 4]>)>(),
            }
        })?;
        levels.push((size, base));
        for _ in 1..level_count {
            let next = size.map(|axis| (axis / 2).max(1));
            let previous = &levels.last().expect("the full-size emitter exists").1;
            let mut down = reserve(next[0] * next[1])?;
            for y in 0..next[1] {
                checkpoint()?;
                for x in 0..next[0] {
                    down.push(area_average(previous, size, next, [x, y]));
                }
            }
            levels.push((next, down));
            size = next;
        }
        Ok(Self { levels })
    }

    pub fn emission(&self) -> &[[f32; 4]] {
        &self.levels[0].1
    }

    pub fn sample(&self, uv: [f32; 2], lod: f32) -> [f32; 4] {
        if uv.into_iter().any(|v| !(0.0..=1.0).contains(&v)) {
            return [0.0; 4];
        }
        let level = lod.clamp(0.0, (self.levels.len() - 1) as f32);
        let index = level.floor() as usize;
        let (size, pixels) = &self.levels[index];
        let lower = sample_level(pixels, *size, uv);
        let blend = level - index as f32;
        if blend == 0.0 {
            return lower;
        }
        let (size, pixels) = &self.levels[index + 1];
        let upper = sample_level(pixels, *size, uv);
        std::array::from_fn(|c| lower[c] * (1.0 - blend) + upper[c] * blend)
    }
}

fn area_average(
    source: &[[f32; 4]],
    input: [usize; 2],
    output: [usize; 2],
    pixel: [usize; 2],
) -> [f32; 4] {
    let step = std::array::from_fn::<_, 2, _>(|axis| input[axis] as f32 / output[axis] as f32);
    let start = std::array::from_fn::<_, 2, _>(|axis| pixel[axis] as f32 * step[axis]);
    let end = std::array::from_fn::<_, 2, _>(|axis| (pixel[axis] + 1) as f32 * step[axis]);
    let mut result = [0.0; 4];
    for y in (start[1].floor() as usize)..(end[1].ceil() as usize).min(input[1]) {
        let dy = end[1].min(y as f32 + 1.0) - start[1].max(y as f32);
        for x in (start[0].floor() as usize)..(end[0].ceil() as usize).min(input[0]) {
            let dx = end[0].min(x as f32 + 1.0) - start[0].max(x as f32);
            let weight = (dx / step[0]) * (dy / step[1]);
            for (channel, value) in result.iter_mut().zip(source[y * input[0] + x]) {
                *channel += value * weight;
            }
        }
    }
    result
}

fn sample_level(pixels: &[[f32; 4]], size: [usize; 2], uv: [f32; 2]) -> [f32; 4] {
    let position =
        std::array::from_fn::<_, 2, _>(|axis| uv[axis] * size[axis] as f32 - PIXEL_CENTRE);
    let mut out = [0.0; 4];
    for (index, weight) in crate::glass::taps(size, position) {
        for (component, value) in out.iter_mut().zip(pixels[index]) {
            *component += value * weight;
        }
    }
    out
}

fn reserve(length: usize) -> Result<Vec<[f32; 4]>, EffectFloatFrameError> {
    let required_bytes = length.checked_mul(16).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(length)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision};
    use mondrian_core::{ColorFrameAlpha, ImageSampling};

    #[test]
    fn light_rays_edge_threshold_uses_physical_pixel_spacing() {
        let pixels = [[0.0, 0.0, 0.0, 1.0], [0.5, 0.5, 0.5, 1.0], [1.0; 4]];
        let input = EffectFloatFrameView::new(
            EffectFrameExtent::new(3, 1),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let controls = LightRaysSourceControls {
            source: LightRaysSource::Edges,
            alpha: LightRaysAlpha::Usual,
            threshold: 0.3,
            alpha_threshold: 0.5,
            luminance: [1.0, 0.0, 0.0],
        };
        assert!(controls.pixel(input, [1, 0], [1.0, 1.0])[3] > 0.0);
        assert_eq!(controls.pixel(input, [1, 0], [2.0, 1.0]), [0.0; 4]);
    }

    #[test]
    fn light_rays_odd_mip_does_not_drop_the_last_column() {
        let mut pixels = [[0.0; 4]; 5];
        pixels[4] = [1.0; 4];
        let left = area_average(&pixels, [5, 1], [2, 1], [0, 0]);
        let right = area_average(&pixels, [5, 1], [2, 1], [1, 0]);
        assert_eq!(left, [0.0; 4]);
        assert_eq!(right, [0.4; 4]);
        assert_eq!(
            area_average(&[left, right], [2, 1], [1, 1], [0, 0]),
            [0.2; 4]
        );
    }
}
