//! Projected source extraction and area-average pyramid for Light Rays.

use crate::rgba_mips::{MipEdge, RgbaMipPyramid};
use crate::{EffectFloatFrameError, EffectFloatFrameView};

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
    /// Pack source extraction controls into the two shader cells.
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
pub struct LightRaysSourcePyramid(RgbaMipPyramid);

impl LightRaysSourcePyramid {
    /// Extract emitter samples and prepare the requested pyramid with cancellation checks.
    pub fn prepare<E: From<EffectFloatFrameError>>(
        input: EffectFloatFrameView<'_>,
        controls: LightRaysSourceControls,
        physical_step: [f32; 2],
        level_count: u32,
        checkpoint: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Self, E> {
        RgbaMipPyramid::prepare(
            input.extent(),
            level_count,
            |pixel| controls.pixel(input, pixel, physical_step),
            checkpoint,
        )
        .map(Self)
    }

    /// Borrow the full-resolution emission level.
    pub fn emission(&self) -> &[[f32; 4]] {
        self.0.base()
    }

    /// Sample the emission pyramid at normalized coordinates and an explicit level of detail.
    pub fn sample(&self, uv: [f32; 2], lod: f32) -> [f32; 4] {
        self.0.sample(uv, lod, MipEdge::TransparentOutside)
    }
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
        let pyramid = RgbaMipPyramid::prepare(
            EffectFrameExtent::new(5, 1),
            3,
            |[x, _]| [if x == 4 { 1.0 } else { 0.0 }; 4],
            &mut || Ok::<_, EffectFloatFrameError>(()),
        )
        .unwrap();
        assert_eq!(
            pyramid.sample([0.75, 0.5], 1.0, MipEdge::TransparentOutside),
            [0.4; 4]
        );
        assert_eq!(
            pyramid.sample([0.5; 2], 2.0, MipEdge::TransparentOutside),
            [0.2; 4]
        );
    }
}
