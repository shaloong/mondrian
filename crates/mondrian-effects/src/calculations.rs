//! Channel extraction and Float32 composition for Calculations (CHN-04).

use crate::{adjustment::EffectRasterRegion, AuxiliaryFloatFrame, AuxiliarySampling};
use mondrian_core::BlendMode;
use std::hash::{Hash, Hasher};

/// One source channel selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CalculationsChannel {
    #[default]
    Rgba = 0,
    Gray = 1,
    Red = 2,
    Green = 3,
    Blue = 4,
    Alpha = 5,
}

impl CalculationsChannel {
    pub(crate) const OPTIONS: &[(&str, &str, Self)] = &[
        ("rgba", "RGBA", Self::Rgba),
        ("gray", "灰度", Self::Gray),
        ("red", "红色", Self::Red),
        ("green", "绿色", Self::Green),
        ("blue", "蓝色", Self::Blue),
        ("alpha", "Alpha", Self::Alpha),
    ];

    fn extract(self, mut pixel: [f32; 4], invert: bool) -> [f32; 4] {
        if invert {
            pixel = pixel.map(|component| 1.0 - component);
        }
        let value = match self {
            Self::Rgba => return pixel,
            Self::Gray => luma(rgb(pixel)),
            Self::Red => pixel[0],
            Self::Green => pixel[1],
            Self::Blue => pixel[2],
            Self::Alpha => return [pixel[3]; 4],
        };
        [value, value, value, pixel[3]]
    }
}

/// Effective Calculations blend menu. Ordinary codes agree with the compositor's blend IDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CalculationsMode {
    #[default]
    Normal = 0,
    Copy = 28,
    Darken = 5,
    Multiply = 2,
    ColorBurn = 8,
    ClassicColorBurn = 29,
    Add = 30,
    Lighten = 6,
    Screen = 3,
    ColorDodge = 7,
    ClassicColorDodge = 31,
    Overlay = 4,
    SoftLight = 10,
    HardLight = 9,
    LinearLight = 19,
    VividLight = 18,
    PinLight = 20,
    Difference = 11,
    ClassicDifference = 32,
    Exclusion = 12,
    Hue = 23,
    Saturation = 24,
    Color = 25,
    Luminosity = 26,
    StencilAlpha = 33,
    StencilLuma = 34,
    SilhouetteAlpha = 35,
    SilhouetteLuma = 36,
    AlphaAdd = 37,
    LuminescentAdd = 38,
}

impl CalculationsMode {
    /// Ordered host menu items, omitting separators.
    pub const OPTIONS: &[(&str, &str, Self)] = &[
        ("normal", "正常", Self::Normal),
        ("copy", "复制", Self::Copy),
        ("darken", "变暗", Self::Darken),
        ("multiply", "正片叠底", Self::Multiply),
        ("color_burn", "颜色加深", Self::ColorBurn),
        ("classic_color_burn", "经典颜色加深", Self::ClassicColorBurn),
        ("add", "相加", Self::Add),
        ("lighten", "变亮", Self::Lighten),
        ("screen", "滤色", Self::Screen),
        ("color_dodge", "颜色减淡", Self::ColorDodge),
        (
            "classic_color_dodge",
            "经典颜色减淡",
            Self::ClassicColorDodge,
        ),
        ("overlay", "叠加", Self::Overlay),
        ("soft_light", "柔光", Self::SoftLight),
        ("hard_light", "强光", Self::HardLight),
        ("linear_light", "线性光", Self::LinearLight),
        ("vivid_light", "亮光", Self::VividLight),
        ("pin_light", "点光", Self::PinLight),
        ("difference", "差值", Self::Difference),
        ("classic_difference", "经典差值", Self::ClassicDifference),
        ("exclusion", "排除", Self::Exclusion),
        ("hue", "色相", Self::Hue),
        ("saturation", "饱和度", Self::Saturation),
        ("color", "颜色", Self::Color),
        ("luminosity", "明度", Self::Luminosity),
        ("stencil_alpha", "Alpha 模版", Self::StencilAlpha),
        ("stencil_luma", "亮度模版", Self::StencilLuma),
        ("silhouette_alpha", "Alpha 轮廓", Self::SilhouetteAlpha),
        ("silhouette_luma", "亮度轮廓", Self::SilhouetteLuma),
        ("alpha_add", "Alpha 相加", Self::AlphaAdd),
        ("luminescent_add", "发光相加", Self::LuminescentAdd),
    ];

    fn overlap(self, base: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        let mode = match self {
            Self::Normal => BlendMode::Normal,
            Self::Darken => BlendMode::Darken,
            Self::Multiply => BlendMode::Multiply,
            Self::ColorBurn => BlendMode::ColorBurn,
            Self::Lighten => BlendMode::Lighten,
            Self::Screen => BlendMode::Screen,
            Self::ColorDodge => BlendMode::ColorDodge,
            Self::Overlay => BlendMode::Overlay,
            Self::SoftLight => BlendMode::SoftLight,
            Self::HardLight => BlendMode::HardLight,
            Self::LinearLight => BlendMode::LinearLight,
            Self::VividLight => BlendMode::VividLight,
            Self::PinLight => BlendMode::PinLight,
            Self::Difference => BlendMode::Difference,
            Self::Exclusion => BlendMode::Exclusion,
            Self::Hue => BlendMode::Hue,
            Self::Saturation => BlendMode::Saturation,
            Self::Color => BlendMode::Color,
            Self::Luminosity => BlendMode::Luminosity,
            Self::ClassicColorBurn => BlendMode::ColorBurn,
            Self::ClassicColorDodge => BlendMode::ColorDodge,
            Self::ClassicDifference => BlendMode::Difference,
            Self::Add => return std::array::from_fn(|i| base[i] + source[i]),
            Self::Copy
            | Self::StencilAlpha
            | Self::StencilLuma
            | Self::SilhouetteAlpha
            | Self::SilhouetteLuma
            | Self::AlphaAdd
            | Self::LuminescentAdd => unreachable!(),
        };
        if matches!(
            mode,
            BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Luminosity
        ) {
            return hsl_overlap(mode, base, source);
        }
        let base = if mode == BlendMode::PinLight {
            // At the half-luma pivot both branches must agree, including
            // when bilinear interpolation straddles the pivot by one ULP.
            base.map(|component| component.clamp(0.0, 1.0))
        } else {
            base
        };
        crate::adjustment::blend_mode_rgb(mode, base, source)
    }
}

fn hsl_overlap(mode: BlendMode, base: [f32; 3], source: [f32; 3]) -> [f32; 3] {
    use crate::adjustment::{lum, sat, set_sat};

    let base = base.map(|component| component.clamp(0.0, 1.0));
    let source = source.map(|component| component.clamp(0.0, 1.0));
    let (color, luminance) = match mode {
        BlendMode::Hue => (set_sat(source, sat(base)), lum(base)),
        BlendMode::Saturation => (set_sat(base, sat(source)), lum(base)),
        BlendMode::Color => (source, lum(base)),
        BlendMode::Luminosity => (base, lum(source)),
        _ => unreachable!(),
    };
    let mean = lum(color);
    let luminance = luminance.clamp(0.0, 1.0);
    // Bound chroma around the requested luminance. A neutral color never
    // divides by the range of a shifted gray, even at black and white.
    let offsets = color.map(|component| component - mean);
    let low = offsets[0].min(offsets[1]).min(offsets[2]);
    let high = offsets[0].max(offsets[1]).max(offsets[2]);
    let mut scale = 1.0_f32;
    if low < 0.0 {
        scale = scale.min(luminance / -low);
    }
    if high > 0.0 {
        scale = scale.min((1.0 - luminance) / high);
    }
    offsets.map(|offset| (luminance + offset * scale).clamp(0.0, 1.0))
}

/// The eight pixel controls. The second source itself is authored on the graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalculationsParameters {
    pub input_channel: CalculationsChannel,
    pub invert_input: bool,
    pub second_channel: CalculationsChannel,
    pub second_opacity: f32,
    pub invert_second: bool,
    pub stretch: bool,
    pub mode: CalculationsMode,
    pub preserve_transparency: bool,
}

impl Default for CalculationsParameters {
    fn default() -> Self {
        Self {
            input_channel: CalculationsChannel::Rgba,
            invert_input: false,
            second_channel: CalculationsChannel::Rgba,
            second_opacity: 0.0,
            invert_second: false,
            stretch: true,
            mode: CalculationsMode::Normal,
            preserve_transparency: false,
        }
    }
}

/// Validated native Calculations controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalculationsGrade(CalculationsParameters);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CalculationsError {
    #[error("second opacity must be finite and within 0–1")]
    SecondOpacity,
}

impl CalculationsGrade {
    /// Validates the authored opacity; enums encode their own boundaries.
    pub fn new(parameters: CalculationsParameters) -> Result<Self, CalculationsError> {
        if !(0.0..=1.0).contains(&parameters.second_opacity) {
            return Err(CalculationsError::SecondOpacity);
        }
        Ok(Self(parameters))
    }

    /// Canonical auxiliary layout with an independent raster and transparent borders.
    pub const SAMPLING: AuxiliarySampling = AuxiliarySampling::new(
        crate::AuxiliaryCoordinateMapping::PrimaryGrid,
        crate::AuxiliaryFilter::Linear,
        crate::AuxiliaryOutOfBounds::Transparent,
    );

    /// Whether a second raster can affect this grade.
    pub fn reads_second(self) -> bool {
        self.0.second_opacity > 0.0
    }

    /// Whether processing the primary by itself can be omitted.
    pub fn is_unary_identity(self) -> bool {
        self.0.input_channel == CalculationsChannel::Rgba && !self.0.invert_input
    }

    /// Whether channel extraction preserves full alpha for opaque input.
    pub fn unary_preserves_opaque_input(self) -> bool {
        !self.0.invert_input || self.0.preserve_transparency
    }

    /// Packed controls shared by the point and auxiliary variants.
    pub fn gpu_controls(self) -> ([f32; 4], [f32; 4]) {
        let p = self.0;
        (
            [
                p.input_channel as u32 as f32,
                p.second_channel as u32 as f32,
                p.second_opacity,
                0.0,
            ],
            [
                p.mode as u32 as f32,
                u32::from(p.invert_input) as f32,
                u32::from(p.invert_second) as f32,
                u32::from(p.preserve_transparency) as f32 + 2.0 * u32::from(p.stretch) as f32,
            ],
        )
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        let (params, flags) = self.gpu_controls();
        params.map(f32::to_bits).hash(state);
        flags.map(f32::to_bits).hash(state);
    }

    fn restore_alpha(self, original: [f32; 4], mut result: [f32; 4]) -> [f32; 4] {
        if self.0.preserve_transparency {
            result[3] = original[3];
        }
        result
    }

    fn unary(self, input: [f32; 4]) -> [f32; 4] {
        self.restore_alpha(
            input,
            self.0.input_channel.extract(input, self.0.invert_input),
        )
    }

    /// Applies the operations to one source sample and one optional second sample.
    /// An absent sample means the centred raster does not cover this pixel.
    pub fn apply_pixel(self, input: [f32; 4], auxiliary: Option<[f32; 4]>) -> [f32; 4] {
        let p = self.0;
        let base = p.input_channel.extract(input, p.invert_input);
        if !self.reads_second() {
            return self.restore_alpha(input, base);
        }
        let source = auxiliary.map_or([0.0; 4], |pixel| {
            p.second_channel.extract(pixel, p.invert_second)
        });
        let blend = mix(base, source, p.second_opacity, p.mode);
        self.restore_alpha(input, blend)
    }
}

fn rgb([r, g, b, _]: [f32; 4]) -> [f32; 3] {
    [r, g, b]
}

fn luma([r, g, b]: [f32; 3]) -> f32 {
    r * 0.2126 + g * 0.7152 + b * 0.0722
}

fn straight(associated: [f32; 3], alpha: f32) -> [f32; 4] {
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    [
        associated[0] / alpha,
        associated[1] / alpha,
        associated[2] / alpha,
        alpha,
    ]
}

fn mix(base: [f32; 4], source: [f32; 4], strength: f32, mode: CalculationsMode) -> [f32; 4] {
    use CalculationsMode::*;
    let alpha_base = base[3].clamp(0.0, 1.0);
    let source_coverage = source[3].clamp(0.0, 1.0);
    let alpha_src = source_coverage * strength;
    let backdrop_weight = alpha_base * (1.0 - alpha_src);

    match mode {
        StencilAlpha | StencilLuma | SilhouetteAlpha | SilhouetteLuma => {
            let matte = if matches!(mode, StencilLuma | SilhouetteLuma) {
                luma(rgb(source)).clamp(0.0, 1.0) * source_coverage
            } else {
                source_coverage
            };
            let retained = if matches!(mode, StencilAlpha | StencilLuma) {
                matte
            } else {
                1.0 - matte
            };
            // Interpolate the retained coverage. Subtracting 1 - matte
            // from 1 discarded faint but visible mattes below 2^-25.
            return [
                base[0],
                base[1],
                base[2],
                alpha_base * ((1.0 - strength) + retained * strength),
            ];
        }
        Copy => {
            let left = alpha_base * (1.0 - strength);
            return straight(
                std::array::from_fn(|i| base[i] * left + source[i] * alpha_src),
                left + alpha_src,
            );
        }
        AlphaAdd => {
            return straight(
                std::array::from_fn(|i| base[i] * alpha_base + source[i] * alpha_src),
                (alpha_base + alpha_src).min(1.0),
            );
        }
        LuminescentAdd => {
            return straight(
                std::array::from_fn(|i| base[i] * backdrop_weight + source[i] * strength),
                alpha_src + backdrop_weight,
            );
        }
        _ => {}
    }
    if alpha_src <= 0.0 {
        return base;
    }
    if alpha_base <= 0.0 {
        return [source[0], source[1], source[2], alpha_src];
    }
    let weight = if matches!(
        mode,
        ClassicColorBurn | ClassicColorDodge | ClassicDifference
    ) {
        1.0
    } else {
        alpha_base
    };
    let overlap = mode.overlap(rgb(base), rgb(source));
    let src_only = alpha_src * (1.0 - weight);
    let intersection = alpha_src * weight;
    straight(
        std::array::from_fn(|i| {
            source[i] * src_only + overlap[i] * intersection + base[i] * backdrop_weight
        }),
        alpha_src + backdrop_weight,
    )
}

/// Applies Calculations to a packed Float32 primary with no second raster.
#[must_use]
pub fn calculations_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: CalculationsGrade,
) -> bool {
    if width.checked_mul(height) != Some(pixels.len()) {
        return false;
    }
    let Ok(()) =
        apply_calculations_controlled(pixels, grade, &mut || Ok::<_, std::convert::Infallible>(()));
    true
}

pub(crate) fn apply_calculations_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: CalculationsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    if grade.is_unary_identity() {
        return Ok(());
    }
    for chunk in pixels.chunks_mut(4096) {
        checkpoint()?;
        for pixel in chunk {
            *pixel = grade.unary(*pixel);
        }
    }
    Ok(())
}

pub(crate) fn apply_calculations_auxiliary_controlled<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    frame: AuxiliaryFloatFrame<'_>,
    grade: CalculationsGrade,
    sampling: AuxiliarySampling,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    let extent = frame.frame.extent();
    if !region.is_valid_for(pixels.len())
        || extent.is_empty()
        || (extent.width() as usize).checked_mul(extent.height() as usize)
            != Some(frame.frame.pixels().len())
    {
        return Ok(false);
    }
    let (origin_x, origin_y) = (region.x(), region.y());
    let width = region.width() as usize;
    let primary = [region.frame_width() as f32, region.frame_height() as f32];
    let secondary = [extent.width() as f32, extent.height() as f32];
    let layout = if grade.0.stretch { primary } else { secondary };
    let offset: [f32; 2] = std::array::from_fn(|i| (primary[i] - layout[i]) * 0.5);
    let sample = |centre: [f32; 2]| {
        let aligned: [f32; 2] = std::array::from_fn(|i| centre[i] - offset[i]);
        if (0..2).any(|i| !(0.0..=layout[i]).contains(&aligned[i])) {
            return None;
        }
        if sampling.mapping == crate::AuxiliaryCoordinateMapping::FrameTransform {
            let uv = std::array::from_fn(|i| aligned[i] / layout[i]);
            return Some(crate::sample_auxiliary_f32(frame, uv, sampling));
        }
        // Preserve 1:1 centres on each axis. A UV round trip can bleed
        // adjacent coverage into a transparent texel, even on the same grid.
        let texel = std::array::from_fn(|i| {
            if layout[i] == secondary[i] {
                aligned[i]
            } else {
                aligned[i] / layout[i] * secondary[i]
            }
        });
        Some(crate::auxiliary::sample_auxiliary_texel_f32(
            frame, texel, sampling,
        ))
    };
    for (chunk_index, chunk) in pixels.chunks_mut(4096).enumerate() {
        checkpoint()?;
        for (within_chunk, pixel) in chunk.iter_mut().enumerate() {
            let index = chunk_index * 4096 + within_chunk;
            let centre = [
                origin_x as f32 + (index % width) as f32 + crate::PIXEL_CENTRE,
                origin_y as f32 + (index / width) as f32 + crate::PIXEL_CENTRE,
            ];
            *pixel = grade.apply_pixel(*pixel, sample(centre));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod numeric_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lower_effect_graph_to_gpu_pipeline, lower_effect_graph_to_gpu_plan, EffectGpuPointOp,
        EffectGpuSpatialPass, EffectGpuStage, EffectType, PreparedEffectProgram,
    };
    use mondrian_core::{
        AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
        WorkingColorSpace,
    };

    fn compile(values: &[(&str, PropertyValue)]) -> std::sync::Arc<crate::CompiledEffectGraph> {
        let kind = EffectType::Calculations;
        let mut effect = crate::instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 9);
        for (key, value) in values {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value.clone())
                .unwrap();
        }
        PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
            .unwrap()
            .evaluate(TimelineTime::ZERO)
            .unwrap()
    }

    #[test]
    fn calculations_zero_opacity_skips_the_auxiliary_binding_but_keeps_extraction() {
        let source = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let graph = compile(&[
            ("second_source", PropertyValue::VisualSource(source)),
            ("input_channel", PropertyValue::Enum("alpha".into())),
            ("invert_input", PropertyValue::Bool(true)),
        ]);
        assert!(graph.auxiliary_inputs().is_empty());
        let plan = lower_effect_graph_to_gpu_plan(&graph).unwrap();
        let [EffectGpuPointOp::Calculations { grade }] = plan.operations() else {
            panic!("expected a primary extraction point op");
        };
        let mut pixels = [[1.25, -0.5, 0.25, 0.25]];
        assert!(calculations_frame_f32(&mut pixels, 1, 1, *grade));
        assert_eq!(pixels, [[0.75; 4]]);
    }

    #[test]
    fn calculations_bound_asset_clip_and_sequence_lower_as_actual_grid_layers() {
        for reference in [
            VisualSourceReference::Asset {
                asset_id: AssetId::new(),
                retime: Default::default(),
            },
            VisualSourceReference::Clip { clip_id: ClipId::new(), retime: Default::default() },
            VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            },
        ] {
            let graph = compile(&[
                ("second_source", PropertyValue::VisualSource(reference)),
                ("second_opacity", PropertyValue::Float(0.5)),
            ]);
            assert_eq!(
                graph.auxiliary_source_binding(0).unwrap().reference(),
                reference
            );
            assert_eq!(
                graph.auxiliary_inputs()[0].role(),
                crate::AuxiliaryRole::Layer
            );
            assert!(matches!(
                lower_effect_graph_to_gpu_pipeline(&graph).unwrap().stages(),
                [EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::Calculations { external_slot: Some(0), .. },
                    ..
                }]
            ));
        }
    }

    #[test]
    fn calculations_stencil_and_alpha_add_use_distinct_coverage_rules() {
        let base = [0.25, 0.5, 0.75, 0.5];
        let source = [0.75, 0.5, 0.25, 0.5];
        let grade = |mode, preserve_transparency| {
            CalculationsGrade::new(CalculationsParameters {
                mode,
                preserve_transparency,
                second_opacity: 1.0,
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!(
            grade(CalculationsMode::StencilAlpha, false).apply_pixel(base, Some(source)),
            [0.25, 0.5, 0.75, 0.25]
        );
        assert_eq!(
            grade(CalculationsMode::StencilAlpha, true).apply_pixel(base, Some(source)),
            base
        );
        assert_eq!(
            grade(CalculationsMode::AlphaAdd, false).apply_pixel(base, Some(source)),
            [0.5, 0.5, 0.5, 1.0]
        );
    }

    #[test]
    fn calculations_centred_absence_is_transparent_even_with_reference_inversion() {
        let grade = CalculationsGrade::new(CalculationsParameters {
            stretch: false,
            invert_second: true,
            second_opacity: 1.0,
            ..Default::default()
        })
        .unwrap();
        let primary = [0.2, 0.3, 0.4, 1.0];
        assert_eq!(grade.apply_pixel(primary, None), primary);
        assert_eq!(grade.apply_pixel(primary, Some([0.0; 4])), [1.0; 4]);
    }

    #[test]
    fn calculations_pin_light_is_continuous_at_the_hdr_overlap_pivot() {
        let grade = CalculationsGrade::new(CalculationsParameters {
            mode: CalculationsMode::PinLight,
            second_opacity: 1.0,
            ..Default::default()
        })
        .unwrap();
        let pivot = 0.5_f32.to_bits();
        let out = std::array::from_fn::<_, 3, _>(|i| {
            let channel = f32::from_bits(pivot + i as u32 - 1);
            grade.apply_pixel(
                [-1.1, 1.5, 0.4, 1.0],
                Some([channel, channel, channel, 1.0]),
            )
        });
        for result in out {
            for (value, expected) in result.into_iter().zip([0.0, 1.0, 0.4, 1.0]) {
                assert!((value - expected).abs() < 2.0e-7);
            }
        }
    }

    #[test]
    fn calculations_hsl_overlap_keeps_out_of_gamut_gray_finite() {
        for mode in [
            CalculationsMode::Hue,
            CalculationsMode::Saturation,
            CalculationsMode::Color,
            CalculationsMode::Luminosity,
        ] {
            let grade = CalculationsGrade::new(CalculationsParameters {
                mode,
                second_opacity: 0.5,
                ..Default::default()
            })
            .unwrap();
            let source = [2.5, 2.5, 2.5, 1.0];
            let result = grade.apply_pixel([3.0, 3.0, 3.0, 1.0], Some(source));
            assert_eq!(result, [2.0, 2.0, 2.0, 1.0], "{mode:?}");
        }
    }

    #[test]
    fn calculations_color_can_transfer_a_gray_ramp_to_black_or_white() {
        let grade = CalculationsGrade::new(CalculationsParameters {
            mode: CalculationsMode::Color,
            second_opacity: 1.0,
            ..Default::default()
        })
        .unwrap();
        for code in 0..=255 {
            let gray = code as f32 / 255.0;
            let source = Some([gray, gray, gray, 1.0]);
            for luminance in [0.0, 1.0] {
                let result = grade.apply_pixel([luminance, luminance, luminance, 1.0], source);
                assert!(
                    result[..3].iter().all(|channel| (*channel - luminance).abs() < 2.0e-7),
                    "gray {code}/255 at luminance {luminance}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn calculations_all_modes_keep_sample_contract_across_hdr_sources() {
        let fixtures = [
            [0.0, 0.0, 0.0, 0.0],
            [7.0, -1.0, 0.2, 0.0],
            [-1.1, -1.1, -1.1, 1.0],
            [2.1, 2.1, 2.1, 0.2],
            [0.15, 0.5, 0.8, 0.6],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let channels = CalculationsChannel::OPTIONS;
        for &(_, _, mode) in CalculationsMode::OPTIONS {
            for (i, &(_, _, first)) in channels.iter().enumerate() {
                for (j, &(_, _, second)) in channels.iter().enumerate() {
                    let grade = CalculationsGrade::new(CalculationsParameters {
                        mode,
                        input_channel: first,
                        second_channel: second,
                        second_opacity: 0.72,
                        invert_input: i % 2 == 0,
                        invert_second: j % 2 != 0,
                        ..Default::default()
                    })
                    .unwrap();
                    for base in fixtures {
                        for auxiliary in fixtures {
                            let result = grade.apply_pixel(base, Some(auxiliary));
                            assert!(
                                result.into_iter().all(f32::is_finite) && (0.0..=1.0).contains(&result[3]),
                                "{mode:?} {first:?} {second:?}, base {base:?}, aux {auxiliary:?}: {result:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
