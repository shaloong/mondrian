//! Scene-linear Light Rays grade and Float32 compositor.

use crate::light_rays_field::{LightRaysAlpha, LightRaysSourceControls, LightRaysSourcePyramid};
use crate::light_rays_trace::{LightRaysTrace, PreparedLightRaysTrace};
use crate::{EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent, PIXEL_CENTRE};
use mondrian_core::ImageSampling;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysOutput {
    FinalImage,
    Sources,
    RaysAlone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum LightRaysComposite {
    Add,
    Screen,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysAppearance {
    pub brightness: f32,
    pub gamma: f32,
    pub saturation: f32,
    pub tint: [f32; 3],
    pub recovery: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysParameters {
    pub output: LightRaysOutput,
    pub composite: LightRaysComposite,
    pub source: LightRaysSourceControls,
    pub trace: LightRaysTrace,
    pub appearance: LightRaysAppearance,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightRaysGrade(LightRaysParameters);

#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum LightRaysError {
    #[error("Light Rays requires finite source, appearance, and coordinate settings")]
    NonFinite,
    #[error("Light Rays source, appearance, or distance controls are outside the native range")]
    Range,
}

impl LightRaysGrade {
    /// Validate the emission, ray tracing and output controls.
    pub fn new(parameters: LightRaysParameters) -> Result<Self, LightRaysError> {
        let LightRaysParameters { source, trace, appearance, .. } = parameters;
        if !trace.angle_degrees.is_finite()
            || !source.luminance.into_iter().all(f32::is_finite)
            || !trace.center.into_iter().all(f32::is_finite)
            || [trace.shimmer, trace.atmosphere]
                .into_iter()
                .any(|noise| !noise.phase.is_finite())
        {
            return Err(LightRaysError::NonFinite);
        }
        let limits = [
            (source.threshold, 0.0, 16.0),
            (source.alpha_threshold, 0.0, 1.0),
            (trace.length, 0.0, 4.0),
            (trace.soften, 0.0, 1.0),
            (appearance.brightness, 0.0, 8.0),
            (appearance.gamma, 0.05, 8.0),
            (appearance.saturation, 0.0, 4.0),
            (appearance.recovery, 0.0, 1.0),
        ];
        if limits.into_iter().any(|(value, min, max)| !(min..=max).contains(&value))
            || !trace.center.into_iter().all(|v| (-16.0..=16.0).contains(&v))
            || !trace.channel_length.into_iter().all(|v| (0.0..=4.0).contains(&v))
            || !appearance.tint.into_iter().all(|v| (0.0..=8.0).contains(&v))
            || [trace.shimmer, trace.atmosphere].into_iter().any(|noise| {
                !(0.0..=1.0).contains(&noise.strength)
                    || !(0.0..=1.0).contains(&noise.detail)
                    || !(0.0..=4.0).contains(&noise.scale)
                    || !(-1.0..=1.0).contains(&noise.horizontal_vertical_ratio)
            })
        {
            return Err(LightRaysError::Range);
        }
        Ok(Self(parameters))
    }

    /// Return the validated emission, tracing and output controls.
    pub const fn parameters(self) -> LightRaysParameters {
        self.0
    }

    fn rays_enabled(self) -> bool {
        self.0.trace.length > 0.0
            && self.0.appearance.brightness > 0.0
            && self.0.trace.channel_length.into_iter().any(|v| v > 0.0)
    }

    /// Whether the final-image mode has no ray contribution.
    pub fn is_identity(self) -> bool {
        self.0.output == LightRaysOutput::FinalImage && !self.rays_enabled()
    }

    /// Whether tracing requires a multiresolution emission field.
    pub fn needs_mips(self) -> bool {
        self.0.output != LightRaysOutput::Sources && self.rays_enabled()
    }

    /// Number of emission levels selected for the actual extent.
    pub fn mip_levels(self, extent: EffectFrameExtent) -> u32 {
        if self.needs_mips() {
            extent.width().max(extent.height()).max(1).ilog2() + 1
        } else {
            1
        }
    }

    /// Total texels required for the selected emission levels.
    pub fn emission_pixels(self, extent: EffectFrameExtent) -> u64 {
        emission_pixels(extent, self.mip_levels(extent))
    }

    pub(crate) fn scratch_bytes(self, extent: EffectFrameExtent) -> usize {
        usize::try_from(self.emission_pixels(extent).saturating_mul(16))
            .unwrap_or(usize::MAX)
            .saturating_add(
                self.mip_levels(extent) as usize
                    * std::mem::size_of::<([usize; 2], Vec<[f32; 4]>)>(),
            )
    }

    pub(crate) fn estimated_cost(self) -> u32 {
        if !self.needs_mips() {
            return 2;
        }
        let lengths = self.0.trace.channel_length;
        let bands = if lengths == [lengths[0]; 3] {
            1
        } else {
            lengths.iter().filter(|&&length| length > 0.0).count() as u32
        };
        4 + bands * crate::light_rays_trace::LIGHT_RAYS_TAPS
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        let LightRaysParameters { output, composite, source, trace, appearance } = self.0;
        (
            output,
            composite,
            source.source,
            source.alpha,
            trace.direction,
            trace.dropoff,
        )
            .hash(state);
        [
            source.threshold,
            source.alpha_threshold,
            trace.angle_degrees,
            trace.length,
            trace.soften,
            appearance.brightness,
            appearance.gamma,
            appearance.saturation,
            appearance.recovery,
        ]
        .into_iter()
        .chain(source.luminance)
        .chain(trace.center)
        .chain(trace.channel_length)
        .chain(appearance.tint)
        .chain(
            [trace.shimmer, trace.atmosphere].into_iter().flat_map(|noise| {
                [
                    noise.strength,
                    noise.detail,
                    noise.scale,
                    noise.horizontal_vertical_ratio,
                    noise.phase,
                ]
            }),
        )
        .for_each(|word| word.to_bits().hash(state));
    }

    /// Resolve source extraction and ray geometry against the physical sampling grid.
    pub fn prepare(self, size: [u32; 2], sampling: ImageSampling) -> PreparedLightRaysTrace {
        let [sx, sy] = sampling.render_scale().map(|value| value.to_f64() as f32);
        let par = sampling.sample_aspect_ratio().to_f64() as f32;
        self.0.trace.prepare(size, [par / sx, sy.recip()])
    }

    /// Packed Float32 layout consumed by the spatial shader.
    pub fn gpu_controls(
        self,
        extent: EffectFrameExtent,
        sampling: ImageSampling,
    ) -> [[f32; 4]; 21] {
        let mut payload = [[0.0; 4]; 21];
        payload[..2].copy_from_slice(&self.0.source.cells());
        payload[2..5].copy_from_slice(&self.appearance_cells());
        payload[5..]
            .copy_from_slice(&self.prepare([extent.width(), extent.height()], sampling).cells());
        payload
    }

    fn appearance_cells(self) -> [[f32; 4]; 3] {
        let [r, g, b] = self.0.appearance.tint;
        let [lr, lg, lb] = self.0.source.luminance;
        [
            [
                self.0.appearance.brightness,
                self.0.appearance.gamma.recip(),
                self.0.appearance.saturation,
                self.0.appearance.recovery,
            ],
            [r, g, b, self.0.output as u32 as f32],
            [lr, lg, lb, self.0.composite as u32 as f32],
        ]
    }

    fn ray_color(self, raw: [f32; 4], emission: [f32; 4], alpha: f32) -> [f32; 4] {
        let appearance = self.0.appearance;
        let gate = if self.0.source.alpha == LightRaysAlpha::MasksSourcesAndOutput {
            alpha
        } else {
            1.0
        };
        let recovery = 1.0 - appearance.recovery * emission[3].clamp(0.0, 1.0);
        let scale = gate * recovery * appearance.brightness;
        if raw[3] <= 0.0 || scale <= 0.0 {
            return [0.0; 4];
        }
        let [r, g, b, a] = raw;
        let straight = [r, g, b].map(|c| (c / a).clamp(0.0, f32::MAX));
        let neutral = (straight[0] * self.0.source.luminance[0]
            + straight[1] * self.0.source.luminance[1])
            + straight[2] * self.0.source.luminance[2];
        let strength = a.clamp(0.0, 1.0) * scale;
        let rgb = std::array::from_fn::<_, 3, _>(|i| {
            let saturated = (neutral + (straight[i] - neutral) * appearance.saturation).max(0.0);
            (saturated.powf(appearance.gamma.recip()) * appearance.tint[i] * strength).min(f32::MAX)
        });
        [rgb[0], rgb[1], rgb[2], strength.min(1.0)]
    }

    fn composite(self, primary: [f32; 4], ray: [f32; 4]) -> [f32; 4] {
        if ray[3] == 0.0 {
            return primary;
        }
        let (base_alpha, ray_alpha) = (primary[3], ray[3]);
        let alpha = ray_alpha + base_alpha * (1.0 - ray_alpha);
        let rgb = std::array::from_fn::<_, 3, _>(|i| {
            let base = primary[i] * base_alpha;
            let result = match self.0.composite {
                LightRaysComposite::Add => base + ray[i],
                LightRaysComposite::Screen => {
                    // Screen the display-range overlap and retain HDR excess.
                    base + ray[i] - base.clamp(0.0, base_alpha) * ray[i].clamp(0.0, ray_alpha)
                }
                LightRaysComposite::Normal => base * (1.0 - ray_alpha) + ray[i],
            };
            (result / alpha).clamp(-f32::MAX, f32::MAX)
        });
        [rgb[0], rgb[1], rgb[2], alpha.min(1.0)]
    }
}

fn emission_pixels(extent: EffectFrameExtent, levels: u32) -> u64 {
    let [width, height] = [extent.width(), extent.height()];
    if extent.is_empty() {
        return 0;
    }
    (0..levels).fold(0u64, |total, level| {
        let [w, h] = [width, height].map(|axis| u64::from((axis >> level).max(1)));
        total.saturating_add(w * h)
    })
}

/// Render a complete scene-linear Float32 frame in straight coverage.
pub fn light_rays_frame_f32(
    primary: EffectFloatFrameView<'_>,
    grade: LightRaysGrade,
) -> Result<crate::EffectFloatFrame, EffectFloatFrameError> {
    let expected = crate::EffectValueFormat::new(
        crate::EffectWorkingPrecision::Float32,
        crate::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightCoverage,
    );
    if primary.format() != expected {
        return Err(EffectFloatFrameError::FormatMismatch { expected, actual: primary.format() });
    }
    primary.validate()?;
    let output = render_light_rays(primary, grade, &mut || Ok::<_, EffectFloatFrameError>(()))?;
    crate::EffectFloatFrame::from_pixels(primary.extent(), expected, primary.sampling(), output)
}

pub(crate) fn render_light_rays<E: From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    grade: LightRaysGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let parameters = grade.parameters();
    let [width, height] = [primary.extent().width(), primary.extent().height()];
    let actual = primary.pixels().len();
    let expected = (width as usize)
        .checked_mul(height as usize)
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    if actual != expected {
        return Err(EffectFloatFrameError::ExtentMismatch { expected, actual }.into());
    }
    let mut output = Vec::new();
    let required_bytes = primary
        .pixels()
        .len()
        .checked_mul(16)
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    output
        .try_reserve_exact(primary.pixels().len())
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    if grade.is_identity() {
        for strip in primary.pixels().chunks(4096) {
            checkpoint()?;
            output.extend_from_slice(strip);
        }
        return Ok(output);
    }
    if parameters.output == LightRaysOutput::RaysAlone && !grade.rays_enabled() {
        for strip in primary.pixels().chunks(4096) {
            checkpoint()?;
            output.resize(output.len() + strip.len(), [0.0; 4]);
        }
        return Ok(output);
    }
    let show_sources = parameters.output == LightRaysOutput::Sources;
    let trace = grade.prepare([width, height], primary.sampling());
    let pyramid = LightRaysSourcePyramid::prepare(
        primary,
        parameters.source,
        trace.physical_step(),
        grade.mip_levels(primary.extent()),
        checkpoint,
    )?;
    for (index, (&pixel, &emission)) in primary.pixels().iter().zip(pyramid.emission()).enumerate()
    {
        if index.is_multiple_of(4096) {
            checkpoint()?;
        }
        let result = if show_sources {
            unassociate(emission)
        } else {
            let center = [
                (index % width as usize) as f32 + PIXEL_CENTRE,
                (index / width as usize) as f32 + PIXEL_CENTRE,
            ];
            let raw = trace.trace(&pyramid, center);
            let ray = grade.ray_color(raw, emission, pixel[3]);
            match parameters.output {
                LightRaysOutput::FinalImage => grade.composite(pixel, ray),
                LightRaysOutput::RaysAlone => unassociate(ray),
                LightRaysOutput::Sources => unreachable!("diagnostic source output uses mip zero"),
            }
        };
        output.push(result);
    }
    Ok(output)
}

fn unassociate([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    if a <= 0.0 {
        [0.0; 4]
    } else {
        [
            (r / a).min(f32::MAX),
            (g / a).min(f32::MAX),
            (b / a).min(f32::MAX),
            a.min(1.0),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::light_rays_field::LightRaysSource;
    use crate::light_rays_trace::{LightRaysDirection, LightRaysDropoff, LightRaysNoise};
    use mondrian_core::ColorFrameAlpha;

    fn fixture() -> LightRaysParameters {
        let off = LightRaysNoise::from_author(false, [0.5, 0.5, 0.1, 0.0, 0.0, 0.2], 0.0);
        LightRaysParameters {
            output: LightRaysOutput::RaysAlone,
            composite: LightRaysComposite::Add,
            source: LightRaysSourceControls {
                source: LightRaysSource::BrightRegions,
                alpha: LightRaysAlpha::IsSource,
                threshold: 0.4,
                alpha_threshold: 0.5,
                luminance: [0.2126, 0.7152, 0.0722],
            },
            trace: LightRaysTrace {
                direction: LightRaysDirection::Directional,
                center: [0.5, 0.95],
                angle_degrees: 0.0,
                length: 0.5,
                channel_length: [1.0, 0.6, 0.0],
                soften: 0.0,
                dropoff: LightRaysDropoff::SlidingWindow,
                shimmer: off,
                atmosphere: off,
            },
            appearance: LightRaysAppearance {
                brightness: 1.0,
                gamma: 1.0,
                saturation: 1.0,
                tint: [1.0; 3],
                recovery: 0.0,
            },
        }
    }

    #[test]
    fn light_rays_peak_scratch_uses_each_exact_mip_extent() {
        let grade = LightRaysGrade::new(fixture()).unwrap();
        let odd = EffectFrameExtent::new(9, 5);
        let thin = EffectFrameExtent::new(1, 9);
        assert_eq!((grade.mip_levels(odd), grade.emission_pixels(odd)), (4, 56));
        assert_eq!(
            (grade.mip_levels(thin), grade.emission_pixels(thin)),
            (4, 16)
        );
        let preview = LightRaysGrade::new(LightRaysParameters {
            output: LightRaysOutput::Sources,
            ..fixture()
        })
        .unwrap();
        assert_eq!(
            (preview.mip_levels(odd), preview.emission_pixels(odd)),
            (1, 45)
        );
    }

    #[test]
    fn light_rays_alpha_source_paints_forward_with_independent_channel_lengths() {
        let pixels = std::array::from_fn::<_, 75, _>(|i| {
            if i % 15 == 5 {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                [7.0, 9.0, 12.0, 0.0]
            }
        });
        let view = EffectFloatFrameView::new(
            crate::EffectFrameExtent::new(15, 5),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let output = render_light_rays(view, LightRaysGrade::new(fixture()).unwrap(), &mut || {
            Ok::<_, EffectFloatFrameError>(())
        })
        .unwrap();
        let left = output[2 * 15 + 3];
        let right = output[2 * 15 + 8];
        assert_eq!(left, [0.0; 4]);
        assert!(right[0] > 0.0 && right[1] > 0.0 && right[3] > 0.0);
        assert_eq!(right[2], 0.0);
    }
}
