use crate::{
    coverage::{has_positive_coverage, straight_rgba_from_premultiplied},
    EffectExecutionError, EffectRenderOp,
};
use mondrian_core::{
    types::{BlendMode, WorkingColorSpace},
    EffectPassBlendPolicy,
};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub(crate) const GAUSSIAN_BOX_PASS_COUNT: usize = 3;

pub use crate::execution::{
    apply_compiled_effect_graph, apply_compiled_effect_graph_pass, CustomEffectRenderProcessor,
};
#[cfg(test)]
use crate::execution::{apply_effect_render_graph, apply_effect_render_plan};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AdjustmentLayerParams {
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub working_color_space: WorkingColorSpace,
    pub blur_radius: f32,
    pub sharpen_amount: f32,
    pub vignette_intensity: f32,
    pub vignette_feather: f32,
    pub chromatic_aberration: f32,
    pub grain_amount: f32,
}

impl Default for AdjustmentLayerParams {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            working_color_space: WorkingColorSpace::LinearRec709,
            blur_radius: 0.0,
            sharpen_amount: 0.0,
            vignette_intensity: 0.0,
            vignette_feather: 0.65,
            chromatic_aberration: 0.0,
            grain_amount: 0.0,
        }
    }
}

impl AdjustmentLayerParams {
    pub fn is_identity(&self) -> bool {
        (self.exposure.abs() <= 1.0e-4)
            && ((self.contrast - 1.0).abs() <= 1.0e-4)
            && ((self.saturation - 1.0).abs() <= 1.0e-4)
            && (self.blur_radius.abs() <= 1.0e-4)
            && (self.sharpen_amount.abs() <= 1.0e-4)
            && (self.vignette_intensity.abs() <= 1.0e-4)
            && (self.chromatic_aberration.abs() <= 1.0e-4)
            && (self.grain_amount.abs() <= 1.0e-4)
    }

    pub fn signature_words(&self) -> [u32; 10] {
        [
            self.exposure.to_bits(),
            self.contrast.to_bits(),
            self.saturation.to_bits(),
            self.working_color_space as u32,
            self.blur_radius.to_bits(),
            self.sharpen_amount.to_bits(),
            self.vignette_intensity.to_bits(),
            self.vignette_feather.to_bits(),
            self.chromatic_aberration.to_bits(),
            self.grain_amount.to_bits(),
        ]
    }
}

pub fn apply_adjustment_layer(
    input: &[u8],
    width: u32,
    height: u32,
    params: AdjustmentLayerParams,
    frame_seed: i64,
) -> Result<Vec<u8>, EffectExecutionError> {
    if params.is_identity() || input.is_empty() || width == 0 || height == 0 {
        return Ok(input.to_vec());
    }

    let mut working = input.to_vec();
    apply_primary_color_adjustments(&mut working, params);

    let Some(blur_radius) = valid_gaussian_radius(params.blur_radius) else {
        return Err(EffectExecutionError::InvalidRenderParameter {
            op: "adjustment_layer",
            parameter: "blur_radius",
        });
    };
    if blur_radius > 1.0e-4 {
        working = gaussian_blur_rgba8(&working, width as usize, height as usize, blur_radius);
    }

    if params.sharpen_amount > 1.0e-4 {
        let blurred = box_blur_rgb(&working, width as usize, height as usize, 1);
        apply_unsharp_mask(
            &mut working,
            &blurred,
            params.sharpen_amount.clamp(0.0, 2.0),
        );
    }

    if params.chromatic_aberration > 1.0e-4 {
        working = apply_chromatic_aberration(
            &working,
            width as usize,
            height as usize,
            params.chromatic_aberration.clamp(0.0, 1.0),
        );
    }

    if params.vignette_intensity > 1.0e-4 {
        apply_vignette(&mut working, width as usize, height as usize, params);
    }

    if params.grain_amount > 1.0e-4 {
        apply_grain(
            &mut working,
            width as usize,
            height as usize,
            params.grain_amount.clamp(0.0, 1.0),
            frame_seed,
        );
    }

    Ok(working)
}

pub(crate) fn apply_render_op(
    working: &mut Vec<u8>,
    width: u32,
    height: u32,
    op: &EffectRenderOp,
    frame_seed: i64,
) -> Result<(), EffectExecutionError> {
    match op {
        EffectRenderOp::ColorAdjust {
            exposure,
            contrast,
            saturation,
            working_color_space,
        } => {
            apply_primary_color_adjustments(
                working,
                AdjustmentLayerParams {
                    exposure: *exposure,
                    contrast: *contrast,
                    saturation: *saturation,
                    working_color_space: *working_color_space,
                    ..AdjustmentLayerParams::default()
                },
            );
        }
        EffectRenderOp::ExposureGrade { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "exposure_grade",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::WhiteBalance { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::WhiteBalanceWorkbook { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "white_balance_workbook",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Primaries { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::HdrGrading { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::AscCdl { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::GamutCompression { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::GamutLimiter { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "gamut_limiter",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::HighlightRecovery { grade } => {
            apply_point_grade_rgba8(working, |rgb| grade.apply(rgb));
        }
        EffectRenderOp::ShadowHighlight { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "shadow_highlight",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ShadowHighlightTemporal { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "shadow_highlight_temporal",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorCompressor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_compressor",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::GamutMapping { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "gamut_mapping",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ThreeWayColor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "three_way_color",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LumetriColor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "lumetri_color",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorCurves { curves } => {
            apply_point_grade_rgba8(working, |rgb| curves.apply(rgb));
        }
        EffectRenderOp::Qualifier { .. } | EffectRenderOp::MattePreview { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "qualifier",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::QualifierKeyer { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "qualifier_keyer",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::HueSaturationLightness { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "hue_saturation_lightness",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::HueSaturation { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "hue_saturation",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BlackAndWhite { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "black_and_white",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::FindEdges { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "find_edges",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Scatter { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "scatter",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::RadialBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "radial_blur",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::ColorOffset { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_offset",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Extract { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "extract",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BrightnessContrast { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "brightness_contrast",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Levels { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "levels",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LinearColorKey { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "linear_color_key",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Split { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "split",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Bulge { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "bulge",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Flip { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "flip",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Ripple { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "ripple",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::WaveWarp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "wave_warp",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Transform { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "transform",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::StabilizationWarp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "stabilization_warp",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CornerPin { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "corner_pin",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::TurbulentDisplace { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "turbulent_displace",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Deband { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "deband",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Glow { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "glow",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::FractalNoise { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "fractal_noise",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Keylight { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "keylight",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::MatteRefine { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "matte_refine",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Ramp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "ramp",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Arithmetic { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "arithmetic",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LeaveColor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "leave_color",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChangeToColor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "change_to_color",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BroadcastSafe { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "broadcast_safe",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::HdrToneMapping { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "hdr_tone_mapping",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Choker { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "choker",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::TestSignals { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "test_signals",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::FourColorGradient { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "four_color_gradient",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Checkerboard { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "checkerboard",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CellPattern { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "cell_pattern",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Fractal { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "fractal",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::RemoveColorMatting { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "remove_color_matting",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::PhotoFilter { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "photo_filter",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Equalize { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "equalize",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::AutoCorrect { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "auto_correct",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::AutoCorrectTemporal { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "auto_correct_temporal",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::PaintBucket { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "paint_bucket",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::PixelPolly { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "pixel_polly",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BallAction { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "ball_action",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Plasma { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "plasma",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Vegas { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vegas",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::JpegDamage { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "jpeg_damage",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Colorama { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "colorama",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChannelCombiner { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "channel_combiner",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Grid { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "grid",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CircleEllipse { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "circle_ellipse",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CircleEllipseV2 { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "circle_ellipse_v2",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Fill { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "fill",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorBalance { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_balance",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Minimax { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "minimax",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SpillSuppressor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "spill_suppressor",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChannelBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "channel_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Median { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "median",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::DustScratches { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "dust_scratches",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::KeyCleaner { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "key_cleaner",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::InnerOuterKey { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "inner_outer_key",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SetMatte { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "set_matte",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::DisplacementMap { .. } => {
            return Err(EffectExecutionError::AuxiliaryRequiresFloat32);
        }
        EffectRenderOp::GrowBounds { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "grow_bounds",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Smear { .. }
        | EffectRenderOp::Reshape { .. }
        | EffectRenderOp::MaskPathStroke { .. }
        | EffectRenderOp::ParticleSystem { .. }
        | EffectRenderOp::DetailPreservingUpscale { .. }
        | EffectRenderOp::VideoCollage { .. }
        | EffectRenderOp::VectorBlur { .. }
        | EffectRenderOp::LightRays { .. }
        | EffectRenderOp::CameraLensBlur { .. }
        | EffectRenderOp::SurfaceMap { .. }
        | EffectRenderOp::LightingEffects { .. }
        | EffectRenderOp::AdvancedLightning { .. }
        | EffectRenderOp::Paint { .. }
        | EffectRenderOp::Liquify { .. }
        | EffectRenderOp::DeadPixelFixer { .. }
        | EffectRenderOp::FilmDamage { .. }
        | EffectRenderOp::Glass { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: crate::execution::effect_render_op_name(op),
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BilateralBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "bilateral_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SmartBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "smart_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SpatialGrain { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "spatial_grain",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChromaticAberrationRemoval { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "chromatic_aberration_removal",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Deinterlace { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "deinterlace",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Watercolor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "watercolor",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Scanlines { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "scanlines",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LightLeak { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "light_leak",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorDifferenceKey { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_difference_key",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CineonConverter { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "cineon_converter",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChromaticAdaptation { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "chromatic_adaptation",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::StarBurst { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "star_burst",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorSpaceTransform { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_space_transform",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::OcioColorSpaceTransform { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "ocio_color_space_transform",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorProfileConverter { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_profile_converter",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::AcesTransform { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "aces_transform",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LightSweep { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "light_sweep",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SolidComposite { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "solid_composite",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Shape { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "shape",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Beam { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "beam",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Strobe { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "strobe",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Highlight { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "highlight",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Abstraction { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "abstraction",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Cartoon { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "cartoon",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::RadialShadow { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "radial_shadow",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ZoomBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "zoom_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::PageTurn { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "page_turn",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::DifferenceMatte { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "difference_matte",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Blend { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "blend",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CleanPlate { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "clean_plate",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SetChannels { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "set_channels",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::AnaglyphStereo { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "anaglyph_stereo",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Calculations { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "calculations",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CompoundArithmetic { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "compound_arithmetic",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CompoundBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "compound_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Texturize { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "texturize",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::PictureInPicture { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "picture_in_picture",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::FilmLook { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "film_look",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Basic3D { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "basic_3d",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::CameraView { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "camera_view",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BlankingFill { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "blanking_fill",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::SelectiveColor { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "selective_color",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Stroke { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "stroke",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LensDistortion { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "lens_distortion",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::LensFlare { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "lens_flare",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::PolarCoordinates { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "polar_coordinates",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Mirror { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "mirror",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Convolution { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "convolution",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Offset { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "offset",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Noise { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "noise",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Spherize { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "spherize",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Magnify { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "magnify",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Dent { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "dent",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Warp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "warp",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::GridWarp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "grid_warp",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::BezierWarp { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "bezier_warp",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::VrRotateSphere { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vr_rotate_sphere",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::VrSphereToPlane { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vr_sphere_to_plane",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::VrProject2D { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vr_project_2d",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::WireRemoval { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "wire_removal",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::SimpleWireRemoval { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "simple_wire_removal",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::RoughenEdges { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "roughen_edges",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::EyedropperFill { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "eyedropper_fill",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Twirl { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "twirl",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::BrushStrokes { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "brush_strokes",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Bevel { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "bevel",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Kaleidoscope { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "kaleidoscope",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::MotionTile { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "motion_tile",
                parameter: "requires_float32",
            })
        }
        EffectRenderOp::Posterize { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "posterize",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Mosaic { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "mosaic",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Threshold { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "threshold",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Tint { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "tint",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Vibrance { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vibrance",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Tritone { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "tritone",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ColorEmboss { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "color_emboss",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Emboss { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "emboss",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::DropShadow { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "drop_shadow",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChannelMixer { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "channel_mixer",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::DirectionalBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "directional_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ShiftChannels { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "shift_channels",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChromaKey { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "chroma_key",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::ChromaKeyWorkbook { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "chroma_key_workbook",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::LumaKeyMatte { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "luma_key_matte",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::GaussianBlur { radius } => {
            let Some(radius) = valid_gaussian_radius(*radius) else {
                return Err(EffectExecutionError::InvalidRenderParameter {
                    op: "gaussian_blur",
                    parameter: "radius",
                });
            };
            if radius > 1.0e-4 {
                *working = gaussian_blur_rgba8(working, width as usize, height as usize, radius);
            }
        }
        EffectRenderOp::GaussianBlurControlled { grade } => {
            if grade.radius() > 1.0e-4 {
                *working = gaussian_blur_rgba8_controlled(
                    working,
                    width as usize,
                    height as usize,
                    *grade,
                );
            }
        }
        EffectRenderOp::Sharpen { amount } => {
            if *amount > 1.0e-4 {
                let blurred = box_blur_rgb(working, width as usize, height as usize, 1);
                apply_unsharp_mask(working, &blurred, amount.clamp(0.0, 2.0));
            }
        }
        EffectRenderOp::Vignette { intensity, feather } => {
            if *intensity > 1.0e-4 {
                apply_vignette(
                    working,
                    width as usize,
                    height as usize,
                    AdjustmentLayerParams {
                        vignette_intensity: *intensity,
                        vignette_feather: *feather,
                        ..AdjustmentLayerParams::default()
                    },
                );
            }
        }
        EffectRenderOp::ChromaticAberration { amount } => {
            if *amount > 1.0e-4 {
                *working = apply_chromatic_aberration(
                    working,
                    width as usize,
                    height as usize,
                    amount.clamp(0.0, 1.0),
                );
            }
        }
        EffectRenderOp::PrismBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "prism_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Grain { amount } => {
            if *amount > 1.0e-4 {
                apply_grain(
                    working,
                    width as usize,
                    height as usize,
                    amount.clamp(0.0, 1.0),
                    frame_seed,
                );
            }
        }
        EffectRenderOp::FilmGrain { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "film_grain",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Invert { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "invert",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::BoxBlur { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "box_blur",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::UnsharpMask { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "unsharp_mask",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::Crop { left, top, right, bottom } => {
            let Some(bounds) = normalized_crop_bounds(width, height, *left, *top, *right, *bottom)
            else {
                return Err(EffectExecutionError::InvalidRenderParameter {
                    op: "crop",
                    parameter: "insets",
                });
            };
            apply_crop_rgba8(working, width, bounds);
        }
        EffectRenderOp::CropControlled { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "crop_controlled",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::VignetteControlled { .. } => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "vignette_controlled",
                parameter: "requires_float32",
            });
        }
        EffectRenderOp::TemporalFrameBlend { .. }
        | EffectRenderOp::TemporalFrameResample { .. }
        | EffectRenderOp::TemporalGrain { .. }
        | EffectRenderOp::Deflicker { .. } => {
            return Err(EffectExecutionError::TemporalFrameProviderRequired);
        }
        EffectRenderOp::Lut3D { lut, intensity, options } => {
            lut.apply_rgba8_in_place_with_options(working, *intensity, *options);
        }
        EffectRenderOp::Custom { key, params, processor, .. } => {
            if let Some(processor) = processor {
                let Some(callback) = processor.rgba8_processor() else {
                    return Err(EffectExecutionError::CustomProcessorUnavailable {
                        key: key.clone(),
                    });
                };
                let mut staged = working.clone();
                let result = catch_unwind(AssertUnwindSafe(|| {
                    callback(&mut staged, width, height, params, frame_seed)
                }))
                .map_err(crate::processor_residency::release_known_processor_panic);
                match result {
                    Ok(Ok(())) if staged.len() == working.len() => *working = staged,
                    Ok(Ok(())) => {
                        let reason = "custom render processor changed the pixel count".to_owned();
                        processor.record_runtime_failure(reason.clone());
                        return Err(EffectExecutionError::CustomProcessorFailed {
                            key: key.clone(),
                            reason,
                        });
                    }
                    Ok(Err(error)) => {
                        let reason = error.to_string();
                        processor.record_runtime_failure(reason.clone());
                        return Err(EffectExecutionError::CustomProcessorFailed {
                            key: key.clone(),
                            reason,
                        });
                    }
                    Err(_) => {
                        let reason = "custom render processor panicked".to_string();
                        processor.record_runtime_failure(reason.clone());
                        return Err(EffectExecutionError::CustomProcessorFailed {
                            key: key.clone(),
                            reason,
                        });
                    }
                }
            } else {
                return Err(EffectExecutionError::CustomProcessorUnavailable { key: key.clone() });
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_custom_render_op_f32(
    working: &mut crate::EffectFloatFrame,
    op: &EffectRenderOp,
    frame_seed: i64,
    session: Option<&mut crate::EffectExecutionSession>,
    caller_owned_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectExecutionError> {
    let mut scope = session.map(crate::EffectExecutionSession::processor_execution);
    apply_custom_render_op_f32_for_role(
        working,
        crate::EffectFloatProcessorInputRole::SingleImage,
        op,
        frame_seed,
        scope.as_mut(),
        caller_owned_bytes,
        control,
    )
}

pub(crate) fn apply_custom_source_op_f32_on_bank(
    output: &mut crate::EffectFloatFrame,
    op: &EffectRenderOp,
    frame_seed: i64,
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    caller_owned_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectExecutionError> {
    let input_role = match op {
        EffectRenderOp::Custom { processor: Some(binding), .. }
            if binding.image_source_contract().is_some() =>
        {
            binding.input_role()
        }
        EffectRenderOp::Custom { key, .. } => {
            return Err(EffectExecutionError::CustomProcessorUnavailable { key: key.clone() });
        }
        _ => {
            return Err(EffectExecutionError::InvalidRenderParameter {
                op: "custom",
                parameter: "operation",
            })
        }
    };
    apply_custom_render_op_f32_for_role(
        output,
        input_role,
        op,
        frame_seed,
        Some(scope),
        caller_owned_bytes,
        control,
    )
}

pub(crate) fn apply_custom_render_op_f32_on_bank(
    working: &mut crate::EffectFloatFrame,
    op: &EffectRenderOp,
    frame_seed: i64,
    scope: &mut crate::processor_residency::FloatProcessorExecution<'_>,
    caller_owned_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectExecutionError> {
    apply_custom_render_op_f32_for_role(
        working,
        crate::EffectFloatProcessorInputRole::SingleImage,
        op,
        frame_seed,
        Some(scope),
        caller_owned_bytes,
        control,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_custom_render_op_f32_for_role(
    working: &mut crate::EffectFloatFrame,
    input_role: crate::EffectFloatProcessorInputRole,
    op: &EffectRenderOp,
    frame_seed: i64,
    execution: Option<&mut crate::processor_residency::FloatProcessorExecution<'_>>,
    caller_owned_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectExecutionError> {
    let EffectRenderOp::Custom { key, params, processor, .. } = op else {
        return Err(EffectExecutionError::InvalidRenderParameter {
            op: "custom",
            parameter: "operation",
        });
    };
    let Some(processor) = processor else {
        return Err(EffectExecutionError::CustomProcessorUnavailable { key: key.clone() });
    };
    apply_bound_float_processor_for_role(
        working,
        input_role,
        key,
        params,
        processor,
        frame_seed,
        execution,
        caller_owned_bytes,
        control,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_bound_float_processor_for_role(
    working: &mut crate::EffectFloatFrame,
    input_role: crate::EffectFloatProcessorInputRole,
    key: &str,
    params: &serde_json::Value,
    processor: &crate::CustomEffectProcessorBinding,
    frame_seed: i64,
    mut execution: Option<&mut crate::processor_residency::FloatProcessorExecution<'_>>,
    caller_owned_bytes: usize,
    control: &mut crate::EffectProcessorControl<'_>,
) -> Result<usize, EffectExecutionError> {
    if processor.input_role() != input_role || !processor.factory_contract_matches() {
        return Err(EffectExecutionError::CustomProcessorUnavailable { key: key.to_owned() });
    }
    control.check().map_err(|_| EffectExecutionError::CustomProcessorStopped {
        reason: control.stop_reason().unwrap_or(crate::EffectProcessorStopReason::Canceled),
    })?;
    let named_input = if matches!(
        input_role,
        crate::EffectFloatProcessorInputRole::NamedImages(_)
    ) {
        if !control.uses_input_service() {
            return Err(EffectExecutionError::InputUnavailable {
                reason: "no invocation named input service is installed".into(),
            });
        }
        Some(
            processor
                .checked_named_inputs()
                .ok_or_else(|| EffectExecutionError::InputUnavailable {
                    reason: "processor has no matching compiled named layout".into(),
                })?
                .clone(),
        )
    } else {
        None
    };
    crate::execution::admit_image_scale(processor.image_scale_requirement(), working.sampling())?;
    let available_working_bytes = if processor.float32_factory().is_some() {
        if let Some(owner) = execution.as_deref_mut() {
            let staging_bytes = if input_role == crate::EffectFloatProcessorInputRole::SingleImage {
                working.len().saturating_mul(std::mem::size_of::<[f32; 4]>())
            } else {
                0
            };
            let occupied = caller_owned_bytes
                .saturating_add(staging_bytes)
                .saturating_add(owner.feedback_bytes(control));
            let limit = owner.working_bytes;
            let available = limit.checked_sub(occupied).ok_or_else(|| {
                EffectExecutionError::CustomProcessorBudgetExceeded {
                    key: key.to_owned(),
                    required_bytes: occupied,
                    budget_bytes: limit,
                }
            })?;
            // Make room before allocating atomic frame staging. The caller
            // supplies every still-owned pixel/coverage allocation in its DAG.
            owner.bank.admit_working(limit, occupied).map_err(|refusal| {
                EffectExecutionError::CustomProcessorBudgetExceeded {
                    key: key.to_owned(),
                    required_bytes: refusal.required_bytes,
                    budget_bytes: refusal.available_bytes,
                }
            })?;
            available
        } else {
            0
        }
    } else {
        usize::MAX
    };
    // Unary writes stay atomic. A source owns unpublished output staging,
    // so move that allocation rather than clone a fictitious incoming image.
    let mut staged = if input_role == crate::EffectFloatProcessorInputRole::SingleImage {
        working.clone()
    } else {
        let empty = crate::EffectFloatFrame::from_validated_parts(
            crate::EffectFrameExtent::new(0, 0),
            working.format(),
            working.sampling(),
            Vec::new(),
        );
        std::mem::replace(working, empty)
    };
    let contract = processor.alpha_contract();
    if input_role == crate::EffectFloatProcessorInputRole::SingleImage
        && !contract.inputs().contains(staged.alpha())
    {
        staged = crate::materialize_straight_coverage(
            staged,
            crate::EffectAlphaConsumer::StraightCoverageOperation,
        )?;
    }
    if input_role == crate::EffectFloatProcessorInputRole::SingleImage
        && !contract.inputs().contains(staged.alpha())
    {
        return Err(crate::EffectFloatFrameError::ConsumerNotAdmitted {
            consumer: crate::EffectAlphaConsumer::StraightCoverageOperation,
            alpha: staged.alpha(),
        }
        .into());
    }
    let input_format = staged.format();
    let input_sampling = staged.sampling();
    let extent = staged.extent();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let result = if let Some(callback) = processor.float32_processor() {
            callback(&mut staged, params, frame_seed)
                .map(|()| 0)
                .map_err(crate::processor_residency::FloatProcessorError::from)
        } else if let (Some(factory), Some(owner), Some(effect_id)) = (
            processor.float32_factory(),
            execution.as_deref_mut(),
            processor.author_occurrence_id(),
        ) {
            let (instances, bytes) = owner.retention_limits;
            let mut invoke = |control: &mut crate::EffectProcessorControl<'_>| {
                owner.bank.process(
                    factory,
                    crate::EffectFloatProcessorPreparation {
                        project_geometry: processor.project_geometry(),
                        input_role,
                        occurrence_id: effect_id,
                        width: extent.width(),
                        height: extent.height(),
                        format: input_format,
                    },
                    processor.revision(),
                    instances,
                    bytes,
                    available_working_bytes,
                    &mut staged,
                    crate::processor_residency::FloatProcessorParameters {
                        json: params,
                        binary: processor.binary_parameters(),
                    },
                    frame_seed,
                    control,
                )
            };
            if let Some(input) = &named_input {
                control.with_named_input_binding(input.clone(), invoke)
            } else {
                invoke(control)
            }
        } else {
            Err(mondrian_core::MondrianError::WorkflowStepFailed {
                step_id: "effect_processor_owner".to_owned(),
                reason:
                    "reusable processor requires a compiler-bound occurrence and execution session"
                        .to_owned(),
            }
            .into())
        };
        let processor_bytes = result?;
        crate::processor_residency::validate_completed_processor_frame(
            &staged,
            extent,
            input_format,
            input_sampling,
            contract,
            input_role,
            control,
        )?;
        Ok(processor_bytes)
    }))
    .map_err(crate::processor_residency::release_known_processor_panic);
    let processor_bytes =
        finish_bound_float_processor_attempt(processor, key, execution, control, result)?;
    *working = staged;
    Ok(processor_bytes)
}

// Every bank action shares the original stop, attribution and quarantine policy.
pub(crate) fn finish_bound_float_processor_attempt<T>(
    processor: &crate::CustomEffectProcessorBinding,
    key: &str,
    execution: Option<&mut crate::processor_residency::FloatProcessorExecution<'_>>,
    control: &mut crate::EffectProcessorControl<'_>,
    result: std::result::Result<
        std::result::Result<T, crate::processor_residency::FloatProcessorError>,
        (),
    >,
) -> Result<T, EffectExecutionError> {
    if let Err(reason) = control.checkpoint() {
        if let (Some(owner), Some(effect_id)) = (execution, processor.author_occurrence_id()) {
            owner.bank.retire_occurrence_after_stop(effect_id, reason);
        }
        return Err(EffectExecutionError::CustomProcessorStopped { reason });
    }
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(crate::processor_residency::FloatProcessorError::InteractiveFrameUnavailable)) => {
            Err(EffectExecutionError::InteractiveFrameUnavailable { key: key.to_owned() })
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::Sequential(error))) => {
            Err(crate::EffectExecutionAdmissionError::from(error).into())
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::ImageLayoutUnavailable)) => {
            Err(EffectExecutionError::ProcessorImageLayoutUnavailable { key: key.to_owned() })
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::ImageOutputUnavailable)) => {
            Err(EffectExecutionError::ProcessorImageOutputUnavailable { key: key.to_owned() })
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::PreflightResourceRefused(
            receipt,
        ))) => Err(EffectExecutionError::ProcessorPreflightResourceRefused {
            key: key.to_owned(),
            receipt: Box::new(receipt),
        }),
        Ok(Err(crate::processor_residency::FloatProcessorError::InputFailed(error))) => Err(*error),
        Ok(Err(crate::processor_residency::FloatProcessorError::FeedbackCapacity { limit })) => {
            Err(EffectExecutionError::ProcessorFeedbackCapacityExceeded { limit })
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::UserBlocked(receipt))) => {
            // UserBlocked preserves a legal resident according to its bank's
            // original byte/count policy. It never enters plugin quarantine.
            Err(EffectExecutionError::ProcessorUserBlocked { key: key.to_owned(), receipt })
        }
        Ok(Err(crate::processor_residency::FloatProcessorError::Budget {
            required_bytes,
            budget_bytes,
        })) => Err(EffectExecutionError::CustomProcessorBudgetExceeded {
            key: key.to_owned(),
            required_bytes,
            budget_bytes,
        }),
        Ok(Err(crate::processor_residency::FloatProcessorError::HostResourceRefused(receipt))) => {
            // The bank has already made the only optional-residency decision.
            // This refusal did not advance DSP or commit the staged frame.
            Err(EffectExecutionError::ProcessorHostResourceRefused {
                key: key.to_owned(),
                receipt: Box::new(receipt),
            })
        }
        Ok(Err(error)) => {
            let reason = error.to_string();
            processor.record_runtime_failure(reason.clone());
            Err(EffectExecutionError::CustomProcessorFailed { key: key.to_owned(), reason })
        }
        Err(_) => {
            let reason = "custom render processor panicked".to_owned();
            processor.record_runtime_failure(reason.clone());
            Err(EffectExecutionError::CustomProcessorFailed { key: key.to_owned(), reason })
        }
    }
}

#[cfg(test)]
pub(crate) fn apply_render_op_f32(
    working: &mut Vec<[f32; 4]>,
    width: u32,
    height: u32,
    op: &EffectRenderOp,
    frame_seed: i64,
) -> bool {
    match apply_render_op_f32_controlled(
        working,
        width,
        height,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        op,
        frame_seed,
        &mut || Ok::<(), Infallible>(()),
    ) {
        Ok(supported) => supported,
        Err(error) => panic!("Float32 kernel failed: {error:?}"),
    }
}

/// Scratch bytes owned by a CPU kernel in addition to its full raster slots.
pub(crate) fn render_op_tile_scratch_bytes(op: &EffectRenderOp, width: u32, height: u32) -> usize {
    match op {
        EffectRenderOp::LumaKeyMatte { prepared } if prepared.thin_pixels() != 0.0 => {
            (width as usize).saturating_mul(height as usize)
        }
        // KEY-14 charges its complete scalar-plane budget as one RGBA-f32
        // scratch frame in `render_op_f32_scratch_frame_upper_bound`; no
        // explicit tile bytes are added on top.
        EffectRenderOp::QualifierKeyer { .. } => 0,
        // COL-09 Stage A is a scalar per-pixel pass with zero heap scratch. The
        // reserved two-plane Stage B budget is charged as one scratch frame in
        // `render_op_f32_scratch_frame_upper_bound`; no tile bytes are added.
        EffectRenderOp::ThreeWayColor { .. } => 0,
        EffectRenderOp::WaveWarp { grade } => grade.column_bytes(width),
        EffectRenderOp::LensDistortion { grade } => grade.projection_bytes(width, height),
        EffectRenderOp::RadialBlur { grade } => grade.projection_bytes(width, height),
        EffectRenderOp::DirectionalBlur { length, direction_degrees } => {
            crate::DirectionalBlurPlan::new(*length, *direction_degrees)
                .map_or(0, |plan| plan.scratch_bytes(width, height))
        }
        EffectRenderOp::BoxBlur { radius, direction, .. } => {
            direction.suffix_bytes(*radius, width, height)
        }
        EffectRenderOp::BilateralBlur { grade } => grade.tile_scratch_bytes(width, height),
        EffectRenderOp::LightRays { grade } => {
            grade.scratch_bytes(crate::EffectFrameExtent::new(width, height))
        }
        EffectRenderOp::CameraLensBlur { grade } => {
            grade.scratch_bytes(crate::EffectFrameExtent::new(width, height))
        }
        EffectRenderOp::AdvancedLightning { grade } if grade.has_emission() => {
            crate::advanced_lightning::LIGHTNING_CPU_GEOMETRY_BYTES
        }
        EffectRenderOp::Paint { grade } => grade.scratch_bytes(width, height),
        EffectRenderOp::Liquify { grade } => grade.scratch_bytes(width, height),
        EffectRenderOp::DeadPixelFixer { grade } => grade.scratch_bytes(width, height),
        EffectRenderOp::Glass { .. } | EffectRenderOp::VectorBlur { .. } => {
            crate::GlassHeightPlan::scratch_bytes(crate::EffectFrameExtent::new(width, height))
        }
        EffectRenderOp::ParticleSystem { particles, blend } => particles
            .len()
            .saturating_mul(std::mem::size_of::<crate::particle_system::RasterParticle>())
            .saturating_add(if blend.uses_tiled_cpu() && !particles.is_empty() {
                2 * crate::particle_system::PARTICLE_BRUSH_INDEX_BYTES as usize
            } else {
                0
            }),
        EffectRenderOp::MaskPathStroke { geometry } => {
            use crate::mask_path_stroke::{
                MASK_PATH_STROKE_MAX_PREPARE_SCRATCH_BYTES, MASK_PATH_STROKE_MAX_RETAINED_BYTES,
            };
            MASK_PATH_STROKE_MAX_PREPARE_SCRATCH_BYTES
                + MASK_PATH_STROKE_MAX_RETAINED_BYTES
                + geometry.extra_prepare_bytes()
        }
        EffectRenderOp::Smear { grade } | EffectRenderOp::Reshape { grade } => {
            grade.preparation_scratch_bytes(crate::EffectFrameExtent::new(width, height))
        }
        _ => 0,
    }
}

/// Peak same-sized scratch images owned by the current CPU Float32 kernel in
/// addition to its caller-owned mutable output.
pub(crate) fn render_op_f32_scratch_frames(op: &EffectRenderOp) -> usize {
    if let EffectRenderOp::RadialBlur { grade } = op {
        return usize::from(!grade.is_identity());
    }
    if let EffectRenderOp::DirectionalBlur { length, .. } = op {
        return usize::from(*length > crate::directional_blur::LENGTH_EPSILON);
    }
    if let EffectRenderOp::BoxBlur { radius, .. } = op {
        return usize::from(*radius > f32::EPSILON);
    }
    if let EffectRenderOp::LensDistortion { grade } = op {
        return usize::from(!grade.is_identity());
    }
    if let EffectRenderOp::WaveWarp { grade } = op {
        return usize::from(!grade.is_identity());
    }
    if let EffectRenderOp::Qualifier { qualifier } = op {
        return usize::from(qualifier.mode() != crate::QualifierMode::ColorMatch);
    }
    if let EffectRenderOp::FilmDamage { grade } = op {
        return 1 + usize::from(grade.has_blur());
    }
    if let EffectRenderOp::PrismBlur { grade } = op {
        // Two full-frame planes when the separable Gaussian is active
        // (horizontal B plus P/T in A); one when only dispersion or vignette
        // runs; none for the exact identity grade, which is never emitted.
        if grade.is_identity() {
            return 0;
        }
        return if grade.is_blur_active() { 2 } else { 1 };
    }
    render_op_f32_scratch_frame_upper_bound(op)
}

/// Scratch budget by operation kind, without inspecting shared prepared state.
pub(crate) const fn render_op_f32_scratch_frame_upper_bound(op: &EffectRenderOp) -> usize {
    match op {
        EffectRenderOp::GaussianBlur { .. }
        | EffectRenderOp::GaussianBlurControlled { .. }
        | EffectRenderOp::Qualifier { .. } => 1,
        // KEY-14 reserves at most two scalar f32 planes (8 bytes/pixel) and
        // conservatively charges one RGBA-f32 scratch frame (16 bytes/pixel).
        EffectRenderOp::QualifierKeyer { .. } => 1,
        // COL-09 reserves at most two scalar f32 mask planes for the future
        // Stage B secondary pass (8 bytes/pixel) and conservatively charges one
        // RGBA-f32 scratch frame (16 bytes/pixel). Stage A allocates none.
        EffectRenderOp::ThreeWayColor { .. } => 1,
        // COL-01 reserves up to two RGBA-f32 frame equivalents for its spatial
        // Stage B sharpen and Stage C passes (mask refine, box blur, local
        // sharpen). Point-only grades allocate none; the spatial path peaks at
        // eight f32 planes = two RGBA-f32 equivalents, this declared ceiling.
        EffectRenderOp::LumetriColor { .. } => 2,
        // Two f32 coverage grids and an inclusive f64 scanline fit in one
        // RGBA32F frame, even at the more expensive single-row aspect ratio.
        EffectRenderOp::DropShadow { grade } => (!grade.is_identity()) as usize,
        // Controlled Crop builds one output plane before copying it back.
        EffectRenderOp::CropControlled { .. } => 1,
        // Prism Blur keeps at most P/T plus the horizontal Gaussian plane.
        // The planner charges both planes for every active blur frame.
        EffectRenderOp::PrismBlur { .. } => 2,
        // COL-14 Shadow/Highlight Stage A uses at most five f32 planes
        // (20 bytes/px), below two RGBA-f32 frame equivalents.
        EffectRenderOp::ShadowHighlight { .. } => 2,
        // Stage B reuses the same five-plane current-frame mapping core (tone,
        // weight, horizontal numerator, horizontal denominator, output mean);
        // its per-frame auto-amount/scene histograms are small scalar stack
        // arrays, not full-frame planes. The schedule charges these two frame
        // equivalents while the N window rasters are still resident.
        EffectRenderOp::ShadowHighlightTemporal { .. } => 2,
        EffectRenderOp::BoxBlur { .. } | EffectRenderOp::DirectionalBlur { .. } => 1,
        EffectRenderOp::UnsharpMask { .. } => 1,
        EffectRenderOp::Flip { grade } => {
            (!grade.is_identity() && !grade.is_frame_permutation()) as usize
        }
        EffectRenderOp::Ripple { .. } => 0,
        EffectRenderOp::WaveWarp { .. } => 1,
        EffectRenderOp::Transform { .. } => 1,
        EffectRenderOp::CornerPin { .. } | EffectRenderOp::StabilizationWarp { .. } => 1,
        EffectRenderOp::TurbulentDisplace { .. } => 1,
        EffectRenderOp::Deband { .. } => 2,
        EffectRenderOp::Glow { .. } => 2,
        EffectRenderOp::FractalNoise { .. } => 0,
        EffectRenderOp::Keylight { .. } => 4,
        EffectRenderOp::MatteRefine { .. } => 4,
        EffectRenderOp::Ramp { .. } => 0,
        EffectRenderOp::Arithmetic { .. } => 0,
        EffectRenderOp::LeaveColor { .. } => 0,
        EffectRenderOp::ChangeToColor { .. } => 0,
        EffectRenderOp::BroadcastSafe { .. } => 0,
        EffectRenderOp::HdrToneMapping { .. } => 0,
        EffectRenderOp::TestSignals { .. } => 0,
        EffectRenderOp::FourColorGradient { .. } => 0,
        EffectRenderOp::Checkerboard { .. } => 0,
        EffectRenderOp::CellPattern { .. } => 0,
        EffectRenderOp::Fractal { .. } => 0,
        EffectRenderOp::RemoveColorMatting { .. } => 0,
        EffectRenderOp::PhotoFilter { .. } => 0,
        EffectRenderOp::Equalize { .. } => 0,
        EffectRenderOp::AutoCorrect { .. } => 0,
        // The temporal window keeps only ≤5 integer histograms (~30 KiB) as
        // scalar data; no full-frame plane or tile scratch.
        EffectRenderOp::AutoCorrectTemporal { .. } => 0,
        EffectRenderOp::PaintBucket { .. } => 0,
        EffectRenderOp::PixelPolly { .. } => 0,
        // Ball Action owns only its heap cell-mean table; no full-frame plane.
        EffectRenderOp::BallAction { .. } => 0,
        // The cancellable generator publishes its private output only on success.
        EffectRenderOp::Plasma { .. } => 1,
        EffectRenderOp::JpegDamage { .. } => 0,
        EffectRenderOp::Colorama { .. } => 0,
        EffectRenderOp::ChannelCombiner { .. } => 0,
        EffectRenderOp::Grid { .. } => 0,
        // Both circle dialects are scalar pixel-local generators; no full-frame
        // plane or tile scratch.
        EffectRenderOp::CircleEllipse { .. } | EffectRenderOp::CircleEllipseV2 { .. } => 0,
        EffectRenderOp::Fill { .. } => 0,
        EffectRenderOp::ColorBalance { .. } => 0,
        // One matte plane plus the separable intermediate: the design budgets
        // two frames of scratch for the alpha morphology.
        EffectRenderOp::Choker { .. } => 2,
        // The erosion writes one intermediate, and the softening pass needs a
        // second matte plane while the composite still reads the source.
        EffectRenderOp::KeyCleaner { .. } => 2,
        // The premultiplied source snapshot is the gate reference for both
        // passes, and the horizontal pass writes a second full-frame plane.
        EffectRenderOp::SmartBlur { .. } => 2,
        EffectRenderOp::SpatialGrain { grade } => {
            if grade.is_identity() {
                0
            } else {
                1
            }
        }
        EffectRenderOp::BilateralBlur { grade } => {
            if grade.filters_neighbors() {
                2
            } else {
                0
            }
        }
        EffectRenderOp::Deinterlace { .. } => 0,
        // The kernel keeps one straight snapshot of the source frame.
        EffectRenderOp::Highlight { .. } => 1,
        // The kernel keeps one straight snapshot of the source frame.
        EffectRenderOp::Watercolor { .. } => 1,
        EffectRenderOp::ChromaticAberrationRemoval { .. }
        | EffectRenderOp::Basic3D { .. }
        | EffectRenderOp::CameraView { .. } => 1,
        EffectRenderOp::BlankingFill { grade } => {
            if grade.warps_top_layer() {
                1
            } else {
                2
            }
        }
        EffectRenderOp::SetMatte { .. } => 0,
        EffectRenderOp::DisplacementMap { .. } => 1,
        EffectRenderOp::DifferenceMatte { .. } => 2,
        // The blend kernel reads at most the second sample, so no scratch
        // frame is needed beyond the destination.
        EffectRenderOp::Blend { .. } => 0,
        // The compound kernel reads at most the second sample, so no scratch
        // frame is needed beyond the destination.
        EffectRenderOp::CompoundArithmetic { .. } => 0,
        EffectRenderOp::Calculations { .. } => 0,
        EffectRenderOp::SetChannels { .. } => 0,
        // The kernel snapshots the primary so resampled taps never read a
        // rewritten pixel: exactly one frame of scratch.
        EffectRenderOp::AnaglyphStereo { .. } => 1,
        EffectRenderOp::CleanPlate { .. } => 0,
        // The kernel stages the whole source picture so the clamped disc taps
        // read an unmodified frame: exactly one frame of scratch.
        EffectRenderOp::CompoundBlur { .. } => 1,
        // The kernel reads only the source pixel and the height map, so no
        // scratch frame is needed beyond the destination.
        EffectRenderOp::Texturize { .. } => 0,
        // The frozen TRF-04 budget charges no scratch frame beyond the
        // destination, even though the kernel snapshots the source raster so
        // the resampled taps never read rewritten pixels.
        EffectRenderOp::PictureInPicture { .. } => 0,
        // The chain pings two intermediate planes for the matte, choke and
        // feather stages, so the frozen budget charges two scratch frames.
        EffectRenderOp::InnerOuterKey { .. } => 2,
        EffectRenderOp::GrowBounds { .. } => 0,
        EffectRenderOp::Smear { .. } | EffectRenderOp::Reshape { .. } => 1,
        EffectRenderOp::DetailPreservingUpscale { .. } => 1,
        EffectRenderOp::Glass { .. } | EffectRenderOp::VectorBlur { .. } => 1,
        EffectRenderOp::LightRays { .. } => 1,
        EffectRenderOp::CameraLensBlur { .. } => 1,
        EffectRenderOp::SurfaceMap { .. } | EffectRenderOp::LightingEffects { .. } => 1,
        EffectRenderOp::AdvancedLightning { .. } => 1,
        EffectRenderOp::Paint { .. } => 2,
        EffectRenderOp::Liquify { .. } => 1,
        EffectRenderOp::DeadPixelFixer { .. } => 1,
        EffectRenderOp::FilmDamage { .. } => 2,
        // The graph owns the disjoint output raster and charges it directly.
        EffectRenderOp::VideoCollage { .. } => 0,
        // One intermediate per pass plus the final destination: the design
        // budgets four same-sized frames for the separable morphology chain.
        EffectRenderOp::Minimax { .. } => 4,
        EffectRenderOp::SpillSuppressor { .. } => 0,
        // The kernel stages one source frame; a two-axis blur swaps the staged
        // copy with the destination, so one frame of scratch covers both axes.
        EffectRenderOp::ChannelBlur { .. } => 1,
        // The median stages one source frame while the sliding histogram reads
        // it, so a single pass needs one frame of scratch.
        EffectRenderOp::Median { .. } => 1,
        // The gate needs the median of the same window, and the window itself
        // reads the staged source, so the repair still needs one scratch frame.
        EffectRenderOp::DustScratches { .. } => 1,
        EffectRenderOp::LensDistortion { .. } => 1,
        EffectRenderOp::Threshold { .. } => 0,
        EffectRenderOp::Tint { .. } => 0,
        EffectRenderOp::Vibrance { .. } => 0,
        EffectRenderOp::Tritone { .. } => 0,
        EffectRenderOp::RadialBlur { .. } => 1,
        EffectRenderOp::Mirror { .. } => 0,
        EffectRenderOp::PolarCoordinates { .. } => 0,
        EffectRenderOp::LensFlare { .. } => 0,
        EffectRenderOp::Bulge { grade } => !grade.is_identity() as usize,
        EffectRenderOp::Split { .. } => 0,
        EffectRenderOp::ColorOffset { .. } => 0,
        EffectRenderOp::Extract { .. } => 0,
        EffectRenderOp::BrightnessContrast { .. } => 0,
        EffectRenderOp::Levels { .. } => 0,
        EffectRenderOp::LinearColorKey { .. } => 0,
        EffectRenderOp::Convolution { .. } => 0,
        EffectRenderOp::Offset { .. } => 0,
        EffectRenderOp::Twirl { .. } => 0,
        EffectRenderOp::Spherize { .. } => 0,
        // The kernel snapshots the straight frame, premultiplies a copy, and
        // samples that copy, so it must never write the source in place.
        EffectRenderOp::Magnify { .. } => 1,
        EffectRenderOp::Dent { .. } => 0,
        EffectRenderOp::Warp { .. } => 1,
        EffectRenderOp::GridWarp { .. } => 1,
        // The kernel snapshots the straight frame and premultiplies a copy, so
        // it must never write the source in place.
        EffectRenderOp::BezierWarp { .. } => 1,
        // The kernel snapshots the straight frame and premultiplies a copy, so
        // it must never write the source in place.
        EffectRenderOp::VrRotateSphere { .. } => 1,
        // The kernel snapshots the straight frame and premultiplies a copy, so
        // it must never write the source in place.
        EffectRenderOp::VrSphereToPlane { .. } => 1,
        EffectRenderOp::VrProject2D { .. } => 1,
        EffectRenderOp::WireRemoval { .. } => 1,
        // Displace and Displace Horizontal stage one premultiplied source
        // snapshot; Fade and Frame Offset need no full-frame scratch.
        EffectRenderOp::SimpleWireRemoval { grade, .. } => grade.style().sampling_scratch_frames(),
        EffectRenderOp::RoughenEdges { .. } => 1,
        EffectRenderOp::EyedropperFill { .. } => 0,
        EffectRenderOp::SelectiveColor { .. } => 0,
        // The kernel snapshots the source frame before writing in place.
        EffectRenderOp::Stroke { .. } => 1,
        EffectRenderOp::Noise { .. } => 0,
        EffectRenderOp::Mosaic { .. } => 0,
        EffectRenderOp::Scatter { grade } => !grade.is_identity() as usize,
        EffectRenderOp::BrushStrokes { grade } => !grade.is_identity() as usize,
        EffectRenderOp::Bevel { .. } => 0,
        EffectRenderOp::Kaleidoscope { grade } => !grade.is_identity() as usize,
        EffectRenderOp::MotionTile { .. } => 1,
        EffectRenderOp::Posterize { .. } => 0,
        EffectRenderOp::ColorEmboss { .. } => 1,
        EffectRenderOp::Emboss { .. } => 1,
        EffectRenderOp::Sharpen { .. } => 2,
        EffectRenderOp::ChromaticAberration { .. } | EffectRenderOp::Custom { .. } => 1,
        // Gamut Limiter v2 is a pure point kernel with no frame-owned scratch.
        EffectRenderOp::GamutLimiter { .. } => 0,
        // FLM-01 Film Grain Stage A is a scalar hash-lattice point kernel: no
        // frame-owned scratch, temporal input or history.
        EffectRenderOp::FilmGrain { .. } => 0,
        // COL-23 Color Compressor is a scalar HSL point grade: no frame-owned
        // scratch, temporal input or history.
        EffectRenderOp::ColorCompressor { .. } => 0,
        // CMT-07 Gamut Mapping is a scalar luminance/HSV point pipeline: no
        // frame-owned scratch, temporal input or history.
        EffectRenderOp::GamutMapping { .. } => 0,
        EffectRenderOp::ColorAdjust { .. }
        | EffectRenderOp::ExposureGrade { .. }
        | EffectRenderOp::WhiteBalance { .. }
        | EffectRenderOp::WhiteBalanceWorkbook { .. }
        | EffectRenderOp::Primaries { .. }
        | EffectRenderOp::HdrGrading { .. }
        | EffectRenderOp::AscCdl { .. }
        | EffectRenderOp::GamutCompression { .. }
        | EffectRenderOp::HighlightRecovery { .. }
        | EffectRenderOp::ColorCurves { .. }
        | EffectRenderOp::HueSaturationLightness { .. }
        | EffectRenderOp::HueSaturation { .. }
        | EffectRenderOp::BlackAndWhite { .. }
        | EffectRenderOp::ShiftChannels { .. }
        | EffectRenderOp::ChannelMixer { .. }
        | EffectRenderOp::FindEdges { .. }
        | EffectRenderOp::ChromaKey { .. }
        | EffectRenderOp::ChromaKeyWorkbook { .. }
        | EffectRenderOp::LumaKeyMatte { .. }
        | EffectRenderOp::MattePreview { .. }
        | EffectRenderOp::Vignette { .. }
        | EffectRenderOp::VignetteControlled { .. }
        | EffectRenderOp::Grain { .. }
        | EffectRenderOp::Invert { .. }
        | EffectRenderOp::Crop { .. }
        | EffectRenderOp::TemporalFrameBlend { .. }
        | EffectRenderOp::TemporalFrameResample { .. }
        | EffectRenderOp::TemporalGrain { .. }
        | EffectRenderOp::Deflicker { .. }
        | EffectRenderOp::Scanlines { .. }
        | EffectRenderOp::LightLeak { .. }
        | EffectRenderOp::ColorDifferenceKey { .. }
        | EffectRenderOp::CineonConverter { .. }
        | EffectRenderOp::ChromaticAdaptation { .. }
        | EffectRenderOp::StarBurst { .. }
        | EffectRenderOp::ColorSpaceTransform { .. }
        | EffectRenderOp::OcioColorSpaceTransform { .. }
        | EffectRenderOp::AcesTransform { .. }
        | EffectRenderOp::LightSweep { .. }
        | EffectRenderOp::MaskPathStroke { .. }
        | EffectRenderOp::Vegas { .. }
        | EffectRenderOp::ParticleSystem { .. }
        | EffectRenderOp::Shape { .. }
        | EffectRenderOp::SolidComposite { .. }
        | EffectRenderOp::Beam { .. }
        | EffectRenderOp::Strobe { .. }
        | EffectRenderOp::Lut3D { .. }
        | EffectRenderOp::ColorProfileConverter { .. } => 0,
        // The two blur passes each keep one full-frame plane.
        EffectRenderOp::Abstraction { .. } => 2,
        // The shade pre-blur and the ink edge pass each keep one plane.
        EffectRenderOp::Cartoon { .. } => 2,
        // The kernel snapshots the straight-alpha source before rewriting it.
        EffectRenderOp::RadialShadow { .. } => 1,
        EffectRenderOp::FilmLook { .. } => 2,
        EffectRenderOp::ZoomBlur { .. } => 0,
        EffectRenderOp::PageTurn { .. } => 0,
    }
}

/// One rectangular pixel buffer positioned in a complete frame coordinate
/// space.
///
/// Spatially local Effect execution may retain only this region, but
/// coordinate-dependent operations must still observe the complete frame's
/// origin and extent. Construction is crate-private because the execution
/// planner proves containment for a partial viewport region. A complete image
/// may lie outside that viewport; its signed placement is independent of storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EffectRasterRegion {
    frame_width: u32,
    frame_height: u32,
    x: i64,
    y: i64,
    width: u32,
    height: u32,
    complete_image: bool,
}

impl EffectRasterRegion {
    pub(crate) const fn full_frame(width: u32, height: u32) -> Self {
        Self {
            frame_width: width,
            frame_height: height,
            x: 0,
            y: 0,
            width,
            height,
            complete_image: true,
        }
    }

    pub(crate) const fn new(
        frame_width: u32,
        frame_height: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            frame_width,
            frame_height,
            x: x as i64,
            y: y as i64,
            width,
            height,
            complete_image: false,
        }
    }

    pub(crate) const fn complete_image(
        frame_width: u32,
        frame_height: u32,
        origin: [i32; 2],
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            frame_width,
            frame_height,
            x: origin[0] as i64,
            y: origin[1] as i64,
            width,
            height,
            complete_image: true,
        }
    }

    /// A complete allocation can be larger than the authoring grid or have a
    /// signed origin. A tile only qualifies when it covers the whole grid.
    const fn is_complete_image(self) -> bool {
        self.complete_image || self.is_full_frame()
    }

    pub(crate) const fn is_full_frame(self) -> bool {
        self.x == 0
            && self.y == 0
            && self.width == self.frame_width
            && self.height == self.frame_height
    }

    pub(crate) const fn frame_width(self) -> u32 {
        self.frame_width
    }

    pub(crate) const fn frame_height(self) -> u32 {
        self.frame_height
    }

    pub(crate) const fn row_width(self) -> usize {
        self.width as usize
    }

    pub(crate) const fn x(self) -> i64 {
        self.x
    }

    pub(crate) const fn y(self) -> i64 {
        self.y
    }

    pub(crate) const fn width(self) -> u32 {
        self.width
    }

    pub(crate) const fn height(self) -> u32 {
        self.height
    }

    pub(crate) fn global_row_start(self, local_y: usize) -> u64 {
        // Existing seeds are modulo 2^32. Extend that same coordinate law to
        // signed image positions without debug-build overflow or recentering.
        self.y
            .wrapping_add(local_y as i64)
            .wrapping_mul(i64::from(self.frame_width))
            .wrapping_add(self.x) as u64
    }

    pub(crate) fn is_valid_for(self, pixel_count: usize) -> bool {
        let right = self.x.checked_add(i64::from(self.width));
        let bottom = self.y.checked_add(i64::from(self.height));
        let expected = usize::try_from(self.width).ok().and_then(|width| {
            usize::try_from(self.height).ok().and_then(|height| width.checked_mul(height))
        });
        let coordinates_valid = if self.complete_image {
            right.is_some() && bottom.is_some()
        } else {
            self.x >= 0
                && self.y >= 0
                && right.is_some_and(|right| right <= i64::from(self.frame_width))
                && bottom.is_some_and(|bottom| bottom <= i64::from(self.frame_height))
        };
        coordinates_valid && expected == Some(pixel_count)
    }
}

/// Execute one Float32 render operation with caller-owned cooperative
/// checkpoints.
///
/// `checkpoint` is invoked before work and at deterministic row/block
/// boundaries inside long-running scalar kernels. An error aborts the
/// operation immediately; callers own the partially mutated private buffer and
/// must not publish it.
#[derive(Debug)]
pub(crate) enum ControlledRenderOpF32Error<E> {
    MaskPathStroke(crate::mask_path_stroke::MaskPathStrokeError),
    ParticleSystem(crate::particle_system::ParticleError),
    OcioColorSpaceTransform(crate::OcioColorSpaceTransformError),
    AutoCorrect(crate::AutoCorrectError),
    ShadowHighlight(crate::ShadowHighlightError),
    PaintBucket(crate::PaintBucketError),
    PixelPolly(crate::PixelPollyError),
    BallAction(crate::BallActionError),
    Plasma(crate::PlasmaError),
    Vegas(crate::VegasError),
    Frame(crate::EffectFloatFrameError),
    Checkpoint(E),
}

impl<E> From<crate::EffectFloatFrameError> for ControlledRenderOpF32Error<E> {
    fn from(error: crate::EffectFloatFrameError) -> Self {
        Self::Frame(error)
    }
}

impl<E> ControlledRenderOpF32Error<E> {
    pub(crate) fn into_execution_error(
        self,
        mask_path_stroke: impl FnOnce(crate::mask_path_stroke::MaskPathStrokeError) -> E,
        particle_system: impl FnOnce(crate::particle_system::ParticleError) -> E,
        ocio: impl FnOnce(crate::OcioColorSpaceTransformError) -> E,
        auto_correct: impl FnOnce(crate::AutoCorrectError) -> E,
        shadow_highlight: impl FnOnce(crate::ShadowHighlightError) -> E,
        paint_bucket: impl FnOnce(crate::PaintBucketError) -> E,
        pixel_polly: impl FnOnce(crate::PixelPollyError) -> E,
        ball_action: impl FnOnce(crate::BallActionError) -> E,
        plasma: impl FnOnce(crate::PlasmaError) -> E,
        vegas: impl FnOnce(crate::VegasError) -> E,
    ) -> E
    where
        E: From<crate::EffectFloatFrameError>,
    {
        match self {
            Self::MaskPathStroke(error) => mask_path_stroke(error),
            Self::ParticleSystem(error) => particle_system(error),
            Self::OcioColorSpaceTransform(error) => ocio(error),
            Self::AutoCorrect(error) => auto_correct(error),
            Self::ShadowHighlight(error) => shadow_highlight(error),
            Self::PaintBucket(error) => paint_bucket(error),
            Self::PixelPolly(error) => pixel_polly(error),
            Self::BallAction(error) => ball_action(error),
            Self::Plasma(error) => plasma(error),
            Self::Vegas(error) => vegas(error),
            Self::Frame(error) => error.into(),
            Self::Checkpoint(error) => error,
        }
    }
}

pub(crate) fn apply_render_op_f32_controlled<E>(
    working: &mut Vec<[f32; 4]>,
    width: u32,
    height: u32,
    sampling: mondrian_core::ImageSampling,
    op: &EffectRenderOp,
    frame_seed: i64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ControlledRenderOpF32Error<E>> {
    apply_render_op_f32_region_controlled(
        working,
        EffectRasterRegion::full_frame(width, height),
        sampling,
        op,
        frame_seed,
        checkpoint,
    )
}

/// Execute one Float32 operation over a retained frame region while preserving
/// complete-frame coordinate semantics.
///
/// Finite-kernel operations may process the admitted halo as a local buffer;
/// the caller is responsible for cropping away halo-edge values. Operations
/// whose implementation requires the complete frame fail closed when supplied
/// a partial region.
pub(crate) fn apply_render_op_f32_region_controlled<E>(
    working: &mut Vec<[f32; 4]>,
    region: EffectRasterRegion,
    sampling: mondrian_core::ImageSampling,
    op: &EffectRenderOp,
    frame_seed: i64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, ControlledRenderOpF32Error<E>> {
    use crate::{
        mask_path_stroke::ControlledMaskPathStrokeError,
        particle_system::{ControlledParticleError, ParticleError, ParticleRaster},
    };
    let extent = crate::EffectFrameExtent::new(region.frame_width, region.frame_height);
    // A partial region was proven nonnegative by `is_valid_for`. A complete
    // image may be placed at a signed origin, which `EffectPixelRoi` cannot
    // represent; the full-frame-only kernels that consume this ROI fail closed
    // for such placements instead of truncating the origin.
    let roi = u32::try_from(region.x)
        .ok()
        .zip(u32::try_from(region.y).ok())
        .map(|(x, y)| crate::EffectPixelRoi::new(x, y, region.width, region.height));
    match op {
        EffectRenderOp::OcioColorSpaceTransform { route } => {
            if !region.is_valid_for(working.len()) {
                return Ok(false);
            }
            crate::ocio_color_space_transform::apply_controlled(route, working, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::MaskPathStroke { geometry } => {
            if !region.is_valid_for(working.len()) {
                return Err(ControlledRenderOpF32Error::MaskPathStroke(
                    crate::mask_path_stroke::MaskPathStrokeError::InvalidPixelBuffer,
                ));
            }
            let Some(roi) = roi else {
                return Ok(false);
            };
            let wrap = |error| match error {
                ControlledMaskPathStrokeError::Layout(error) => {
                    ControlledRenderOpF32Error::MaskPathStroke(error)
                }
                ControlledMaskPathStrokeError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            };
            let layout = geometry.prepare_controlled(extent, sampling, checkpoint).map_err(wrap)?;
            layout.apply_region_f32_controlled(working, roi, checkpoint).map_err(wrap)?;
            Ok(true)
        }
        EffectRenderOp::ParticleSystem { particles, blend } => {
            if !region.is_valid_for(working.len()) {
                return Err(ControlledRenderOpF32Error::ParticleSystem(
                    ParticleError::InvalidRaster,
                ));
            }
            let Some(roi) = roi else {
                return Ok(false);
            };
            checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint)?;
            ParticleRaster::prepare(particles, extent, sampling)
                .map_err(ControlledRenderOpF32Error::ParticleSystem)?
                .apply_region_f32(working, roi, *blend, checkpoint)
                .map_err(|error| match error {
                    ControlledParticleError::Particle(error) => {
                        ControlledRenderOpF32Error::ParticleSystem(error)
                    }
                    ControlledParticleError::Caller(error) => {
                        ControlledRenderOpF32Error::Checkpoint(error)
                    }
                })?;
            Ok(true)
        }
        EffectRenderOp::LightRays { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let view = crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(region.width, region.height),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                sampling,
                working,
            );
            *working = crate::light_rays::render_light_rays(view, **grade, &mut || {
                checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint)
            })?;
            Ok(true)
        }
        EffectRenderOp::AutoCorrect { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::auto_correct::apply_auto_correct_f32_controlled(
                working.as_mut_slice(),
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::auto_correct::AutoCorrectControlledError::AutoCorrect(error) => {
                    ControlledRenderOpF32Error::AutoCorrect(error)
                }
                crate::auto_correct::AutoCorrectControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })
        }
        // The bounded temporal op needs exact current/past/future samples that
        // only the temporal executor holds. The single-frame CPU dispatcher
        // refuses it before touching any pixel, for full and partial regions.
        EffectRenderOp::AutoCorrectTemporal { .. } => Err(ControlledRenderOpF32Error::AutoCorrect(
            crate::AutoCorrectError::TemporalWindowRequired,
        )),
        // Stage-B Shadow/Highlight likewise needs the exact current/past/future
        // window owned only by the temporal executor. The single-frame CPU
        // dispatcher refuses it typed before touching any pixel, full or partial.
        EffectRenderOp::ShadowHighlightTemporal { .. } => {
            Err(ControlledRenderOpF32Error::ShadowHighlight(
                crate::ShadowHighlightError::TemporalWindowRequired,
            ))
        }
        EffectRenderOp::PaintBucket { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let changed = crate::paint_bucket::apply_paint_bucket_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::paint_bucket::PaintBucketControlledError::PaintBucket(error) => {
                    ControlledRenderOpF32Error::PaintBucket(error)
                }
                crate::paint_bucket::PaintBucketControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })?;
            // The adjustment dispatcher reports whether the op was admitted.
            // An unchanged raster (empty frame or fully masked preview) is still
            // a successfully executed Paint Bucket node.
            let _ = changed;
            Ok(true)
        }
        EffectRenderOp::PixelPolly { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let changed = crate::pixel_polly::apply_pixel_polly_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::pixel_polly::PixelPollyControlledError::PixelPolly(error) => {
                    ControlledRenderOpF32Error::PixelPolly(error)
                }
                crate::pixel_polly::PixelPollyControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })?;
            let _ = changed;
            Ok(true)
        }
        EffectRenderOp::BallAction { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let changed = crate::ball_action::apply_ball_action_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::ball_action::BallActionControlledError::BallAction(error) => {
                    ControlledRenderOpF32Error::BallAction(error)
                }
                crate::ball_action::BallActionControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })?;
            let _ = changed;
            Ok(true)
        }
        EffectRenderOp::Plasma { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let changed = crate::plasma::apply_plasma_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::plasma::PlasmaControlledError::Plasma(error) => {
                    ControlledRenderOpF32Error::Plasma(error)
                }
                crate::plasma::PlasmaControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })?;
            let _ = changed;
            Ok(true)
        }
        EffectRenderOp::Vegas { grade, masks } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let changed = crate::vegas::execute_vegas_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                None,
                grade,
                masks,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::vegas::VegasControlledError::Vegas(error) => {
                    ControlledRenderOpF32Error::Vegas(error)
                }
                crate::vegas::VegasControlledError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
            })?;
            let _ = changed;
            Ok(true)
        }
        EffectRenderOp::LumaKeyMatte { prepared } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::apply_luma_key_matte_rgba_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                prepared,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::LumaKeyMatteError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
                crate::LumaKeyMatteError::AllocationUnavailable { required_bytes } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::AllocationUnavailable { required_bytes },
                    )
                }
                crate::LumaKeyMatteError::ExtentOverflow => {
                    ControlledRenderOpF32Error::Frame(crate::EffectFloatFrameError::ExtentOverflow)
                }
                crate::LumaKeyMatteError::FrameTooSmall { expected, actual } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::ExtentMismatch { expected, actual },
                    )
                }
                crate::LumaKeyMatteError::RoiOutsideFrame { .. } => {
                    ControlledRenderOpF32Error::Frame(crate::EffectFloatFrameError::ExtentOverflow)
                }
            })?;
            Ok(true)
        }
        EffectRenderOp::QualifierKeyer { keyer } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::apply_qualifier_keyer_rgba_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                keyer,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::QualifierKeyerExecutionError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
                crate::QualifierKeyerExecutionError::AllocationUnavailable { required_bytes } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::AllocationUnavailable { required_bytes },
                    )
                }
                crate::QualifierKeyerExecutionError::ExtentOverflow => {
                    ControlledRenderOpF32Error::Frame(crate::EffectFloatFrameError::ExtentOverflow)
                }
                crate::QualifierKeyerExecutionError::FrameTooSmall { expected, actual } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::ExtentMismatch { expected, actual },
                    )
                }
            })?;
            Ok(true)
        }
        EffectRenderOp::ThreeWayColor { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::apply_three_way_color_rgba_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::ThreeWayColorExecutionError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
                crate::ThreeWayColorExecutionError::ExtentOverflow => {
                    ControlledRenderOpF32Error::Frame(crate::EffectFloatFrameError::ExtentOverflow)
                }
                crate::ThreeWayColorExecutionError::FrameTooSmall { expected, actual } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::ExtentMismatch { expected, actual },
                    )
                }
            })?;
            Ok(true)
        }
        EffectRenderOp::LumetriColor { grade } => {
            // COL-01 Stage A+B+C is FullFrame: a partial region is unreachable
            // in a planned graph and fails closed without touching the buffer.
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::apply_lumetri_color_rgba_f32_controlled(
                working.as_mut_slice(),
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
            .map_err(|error| match error {
                crate::LumetriColorExecutionError::Checkpoint(error) => {
                    ControlledRenderOpF32Error::Checkpoint(error)
                }
                crate::LumetriColorExecutionError::ExtentOverflow => {
                    ControlledRenderOpF32Error::Frame(crate::EffectFloatFrameError::ExtentOverflow)
                }
                crate::LumetriColorExecutionError::FrameTooSmall { expected, actual } => {
                    ControlledRenderOpF32Error::Frame(
                        crate::EffectFloatFrameError::ExtentMismatch { expected, actual },
                    )
                }
            })?;
            Ok(true)
        }
        EffectRenderOp::AdvancedLightning { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            let view = crate::EffectFloatFrameView::new(
                extent,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                sampling,
                working,
            );
            *working = crate::advanced_lightning::lightning_pixels(
                view,
                extent,
                crate::EffectRasterBounds::from_extent(extent),
                **grade,
                &mut || checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint),
            )?;
            Ok(true)
        }
        EffectRenderOp::FilmDamage { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            let view = crate::EffectFloatFrameView::new(
                extent,
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                sampling,
                working,
            );
            *working = crate::film_damage::film_damage_pixels(
                view,
                extent,
                crate::EffectRasterBounds::from_extent(extent),
                **grade,
                &mut || checkpoint().map_err(ControlledRenderOpF32Error::Checkpoint),
            )?;
            Ok(true)
        }
        _ => apply_render_op_f32_region_impl(working, region, sampling, op, frame_seed, checkpoint)
            .map_err(ControlledRenderOpF32Error::Checkpoint),
    }
}

fn apply_render_op_f32_region_impl<E>(
    working: &mut Vec<[f32; 4]>,
    region: EffectRasterRegion,
    sampling: mondrian_core::ImageSampling,
    op: &EffectRenderOp,
    frame_seed: i64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    if !region.is_valid_for(working.len()) {
        return Ok(false);
    }
    let width = region.width;
    let height = region.height;
    match op {
        EffectRenderOp::ColorAdjust {
            exposure,
            contrast,
            saturation,
            working_color_space,
        } => {
            apply_primary_color_adjustments_f32_controlled(
                working.as_mut_slice(),
                AdjustmentLayerParams {
                    exposure: *exposure,
                    contrast: *contrast,
                    saturation: *saturation,
                    working_color_space: *working_color_space,
                    ..AdjustmentLayerParams::default()
                },
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ExposureGrade { grade } => {
            crate::apply_exposure_grade_rgba_f32_controlled(working, *grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::WhiteBalance { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::WhiteBalanceWorkbook { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Primaries { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::HdrGrading { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::AscCdl { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::GamutCompression { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::GamutLimiter { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::HighlightRecovery { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::ColorCurves { curves } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| curves.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::HueSaturationLightness { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::HueSaturation { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::BlackAndWhite { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::FindEdges { grade } => crate::find_edges::apply_find_edges_f32_controlled(
            working,
            width as usize,
            height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Scatter { grade } => {
            // The hash uses absolute raster coordinates.
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::scatter::apply_scatter_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::RadialBlur { grade } => {
            crate::radial_blur::apply_radial_blur_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::ColorOffset { grade } => {
            crate::color_offset::apply_color_offset_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Extract { grade } => crate::extract::apply_extract_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::BrightnessContrast { grade } => {
            crate::brightness_contrast::apply_brightness_contrast_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Levels { grade } => {
            crate::levels::apply_levels_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::LinearColorKey { grade } => {
            crate::linear_color_key::apply_linear_color_key_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Split { grade } => crate::split::apply_split_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Bulge { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::bulge::apply_bulge_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Flip { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::flip::apply_flip_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::Ripple { grade } => crate::ripple::apply_ripple_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::WaveWarp { grade } => crate::wave_warp::apply_wave_warp_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Transform { grade } => {
            crate::transform::apply_transform_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::StabilizationWarp { warp } => {
            crate::stabilization::apply_stabilization_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *warp,
                checkpoint,
            )
        }
        EffectRenderOp::CornerPin { grade } => {
            crate::corner_pin::apply_corner_pin_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::TurbulentDisplace { grade } => {
            crate::turbulent_displace::apply_turbulent_displace_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Deband { grade } => {
            crate::deband::apply_deband_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Glow { grade } => {
            crate::glow::apply_glow_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::FractalNoise { grade } => {
            crate::fractal_noise::apply_fractal_noise_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Keylight { grade } => {
            crate::keylight::apply_keylight_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::MatteRefine { grade } => {
            crate::matte_refine::apply_matte_refine_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Ramp { grade } => {
            crate::ramp::apply_ramp_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Arithmetic { grade } => {
            crate::arithmetic::apply_arithmetic_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::LeaveColor { grade } => {
            crate::leave_color::apply_leave_color_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::ChangeToColor { grade } => {
            crate::change_to_color::apply_change_to_color_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::BroadcastSafe { grade } => {
            crate::broadcast_safe::apply_broadcast_safe_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::HdrToneMapping { grade } => {
            crate::hdr_tone_mapping::apply_hdr_tone_mapping_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::RemoveColorMatting { grade } => {
            crate::remove_color_matting::apply_remove_color_matting_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::PhotoFilter { grade } => {
            crate::photo_filter::apply_photo_filter_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        // Equalize histograms the entire raster, so a partial region must not be
        // lowered through the unary region path.
        EffectRenderOp::Equalize { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::equalize::apply_equalize_f32_controlled(
                working.as_mut_slice(),
                grade,
                checkpoint,
            )
        }
        // AutoCorrect requires the complete frame and is intercepted by the
        // region wrapper before the unary implementation is reached.
        EffectRenderOp::AutoCorrect { .. } => Ok(false),
        // AutoCorrectTemporal is intercepted and explicitly refused by the
        // region wrapper; this unary fallback never executes it.
        EffectRenderOp::AutoCorrectTemporal { .. } => Ok(false),
        // Paint Bucket reads the whole frame while flood-filling and is
        // intercepted by the region wrapper before the unary path is reached.
        EffectRenderOp::PaintBucket { .. } => Ok(false),
        // Pixel Polly is full-frame only and is intercepted by the region
        // wrapper before the unary path is reached.
        EffectRenderOp::PixelPolly { .. } => Ok(false),
        // Ball Action is full-frame only and is intercepted by the region
        // wrapper before the unary path is reached.
        EffectRenderOp::BallAction { .. } => Ok(false),
        // Plasma is a full-frame generator and is intercepted by the region
        // wrapper before the unary path is reached.
        EffectRenderOp::Plasma { .. } => Ok(false),
        EffectRenderOp::JpegDamage { grade } => {
            crate::jpeg_damage::apply_jpeg_damage_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Colorama { grade } => {
            crate::colorama::apply_colorama_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::ChannelCombiner { grade } => {
            crate::channel_combiner::apply_channel_combiner_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Choker { grade } => {
            crate::choker::apply_choker_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Minimax { grade } => {
            crate::minimax::apply_minimax_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ChannelBlur { grade } => {
            crate::channel_blur::apply_channel_blur_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Median { grade } => {
            crate::median::apply_median_f32_controlled(
                working,
                region.width,
                region.height,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::DustScratches { grade } => {
            crate::dust_scratches::apply_dust_scratches_f32_controlled(
                working,
                region.width,
                region.height,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::KeyCleaner { grade } => {
            crate::key_cleaner::apply_key_cleaner_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::SetMatte { grade } => {
            crate::set_matte::apply_set_matte_self_controlled(working, *grade, checkpoint)
        }
        EffectRenderOp::DisplacementMap { .. } => Ok(false),
        // The difference matte reads a second raster, so the unary dispatch
        // cannot lower it; the auxiliary path owns the kernel.
        EffectRenderOp::DifferenceMatte { .. } => Ok(false),
        // The blend reads a second raster, so the unary dispatch cannot lower
        // it; the auxiliary path owns the kernel.
        EffectRenderOp::Blend { .. } => Ok(false),
        EffectRenderOp::CleanPlate { .. } => Ok(false),
        // Compound arithmetic reads a second raster, so the unary dispatch
        // cannot lower it; the auxiliary path owns the kernel.
        EffectRenderOp::CompoundArithmetic { .. } => Ok(false),
        EffectRenderOp::SetChannels { grade } => {
            crate::set_channels::apply_set_channels_controlled(working, *grade, checkpoint)?;
            Ok(true)
        }
        // The anaglyph combination reads a second raster and samples arbitrary
        // positions, so the unary dispatch cannot lower it; the auxiliary path
        // owns the kernel.
        EffectRenderOp::AnaglyphStereo { .. } => Ok(false),
        EffectRenderOp::Calculations { grade } => {
            crate::calculations::apply_calculations_controlled(working, *grade, checkpoint)?;
            Ok(true)
        }
        // Compound blur reads a second raster and samples the whole frame, so
        // the unary dispatch cannot lower it; the auxiliary path owns the kernel.
        EffectRenderOp::CompoundBlur { .. } => Ok(false),
        // Texturize reads a second raster and reads it on its own grid, so the
        // unary dispatch cannot lower it; the auxiliary path owns the kernel.
        EffectRenderOp::Texturize { .. } => Ok(false),
        // Picture in picture resamples the complete source raster, so the
        // unary region dispatch cannot lower a partial region.
        EffectRenderOp::PictureInPicture { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::picture_in_picture::apply_picture_in_picture_controlled(
                working.as_mut_slice(),
                width,
                height,
                grade,
                checkpoint,
            )
        }
        // Inner/outer key samples the estimate from the whole frame and its
        // separable stages read beyond a partial region, so the unary region
        // dispatch only lowers the full frame.
        EffectRenderOp::InnerOuterKey { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::key_inner_outer::apply_inner_outer_key_f32_controlled(
                working.as_mut_slice(),
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        // These operations use the complete graph's raster and auxiliary inputs.
        EffectRenderOp::Glass { .. }
        | EffectRenderOp::VectorBlur { .. }
        | EffectRenderOp::CameraLensBlur { .. }
        | EffectRenderOp::SurfaceMap { .. }
        | EffectRenderOp::LightingEffects { .. }
        | EffectRenderOp::VideoCollage { .. } => Ok(false),
        EffectRenderOp::GrowBounds { grade } => Ok(grade.output_outset() == [0, 0]),
        EffectRenderOp::DetailPreservingUpscale { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            grade.apply_unity_controlled(
                working,
                crate::EffectFrameExtent::new(width, height),
                checkpoint,
            )
        }
        EffectRenderOp::Smear { grade } | EffectRenderOp::Reshape { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            grade.apply_controlled(
                working,
                crate::EffectFrameExtent::new(width, height),
                sampling,
                checkpoint,
            )
        }
        EffectRenderOp::Watercolor { grade } => crate::watercolor::apply_watercolor_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            grade,
            checkpoint,
        ),
        EffectRenderOp::Scanlines { grade } => crate::scanlines::apply_scanlines_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            grade,
            checkpoint,
        ),
        EffectRenderOp::Abstraction { grade } => {
            crate::abstraction::apply_abstraction_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::Cartoon { grade } => crate::cartoon::apply_cartoon_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            grade,
            checkpoint,
        ),
        EffectRenderOp::RadialShadow { grade } => {
            crate::radial_shadow::apply_radial_shadow_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::ZoomBlur { grade } => crate::zoom_blur::apply_zoom_blur_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::PageTurn { grade } => crate::page_turn::apply_page_turn_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::FilmLook { grade } => crate::film_look::apply_film_look_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            grade,
            checkpoint,
        ),
        EffectRenderOp::Deinterlace { grade } => {
            crate::deinterlace::apply_deinterlace_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::ChromaticAberrationRemoval { grade } => {
            crate::chromatic_aberration_removal::apply_chromatic_aberration_removal_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Basic3D { grade } => crate::basic_3d::apply_basic_3d_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::CameraView { grade } => {
            crate::camera_view::apply_camera_view_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::BlankingFill { grade } => {
            crate::blanking_fill::apply_blanking_fill_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::BilateralBlur { grade } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::bilateral_blur::apply_bilateral_blur_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::SmartBlur { grade } => {
            crate::smart_blur::apply_smart_blur_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::SpatialGrain { grade } => {
            if grade.calibration().is_some() {
                return Ok(false);
            }
            crate::grain_spatial::apply_grain_spatial_controlled(
                working,
                [region.width as usize, region.height as usize],
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::TestSignals { grade } => {
            crate::test_signals::apply_test_signals_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::FourColorGradient { grade } => {
            crate::four_color_gradient::apply_four_color_gradient_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Checkerboard { grade } => {
            crate::checkerboard::apply_checkerboard_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::CellPattern { grade } => {
            crate::cell_pattern::apply_cell_pattern_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Fractal { grade } => {
            crate::fractal::apply_fractal_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                region.frame_width() as usize,
                region.frame_height() as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Grid { grade } => {
            crate::grid::apply_grid_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::CircleEllipse { grade } => {
            crate::circle_ellipse::apply_circle_ellipse_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::CircleEllipseV2 { grade } => {
            crate::circle_ellipse_v2::apply_circle_ellipse_v2_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Fill { grade } => {
            crate::fill::apply_fill_f32_region_controlled(
                working,
                region.x as usize,
                region.y as usize,
                region.width as usize,
                region.height as usize,
                region.frame_width(),
                region.frame_height(),
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ColorBalance { grade } => {
            crate::color_balance::apply_color_balance_f32_controlled(working, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::SelectiveColor { grade } => {
            crate::selective_color::apply_selective_color_f32_region_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Stroke { grade } => {
            crate::stroke::apply_stroke_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::SpillSuppressor { grade } => {
            crate::spill_suppressor::apply_spill_suppressor_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::LensDistortion { grade } => {
            crate::lens_distortion::apply_lens_distortion_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::LensFlare { grade } => crate::lens_flare::apply_lens_flare_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::PolarCoordinates { grade } => {
            crate::polar_coordinates::apply_polar_coordinates_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Mirror { grade } => crate::mirror::apply_mirror_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Noise { grade } => crate::noise::apply_noise_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Spherize { grade } => crate::spherize::apply_spherize_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Magnify { grade } => crate::magnify::apply_magnify_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Dent { grade } => crate::dent::apply_dent_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Warp { grade } => crate::warp::apply_warp_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::GridWarp { grade } => crate::grid_warp::apply_grid_warp_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::BezierWarp { grade } => {
            crate::bezier_warp::apply_bezier_warp_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::VrRotateSphere { grade } => {
            crate::vr_rotate_sphere::apply_vr_rotate_sphere_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::VrSphereToPlane { grade } => {
            crate::vr_sphere_to_plane::apply_vr_sphere_to_plane_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::VrProject2D { grade } => {
            crate::vr_project_2d::apply_vr_project_2d_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::WireRemoval { grade } => {
            crate::wire_removal::apply_wire_removal_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::SimpleWireRemoval { grade, frame_shift } => {
            // A Frame Offset node must never be silently evaluated as its
            // current frame by the single-frame dispatcher: only the temporal
            // executor may supply the target-frame sample. A partial region is
            // likewise refused because band geometry is in full-frame pixel
            // coordinates.
            if frame_shift.is_some() || !region.is_complete_image() {
                return Ok(false);
            }
            match crate::simple_wire_removal::apply_simple_wire_removal_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            ) {
                Ok(supported) => Ok(supported),
                Err(crate::SimpleWireRemovalControlledError::Checkpoint(error)) => Err(error),
                Err(crate::SimpleWireRemovalControlledError::ExtentMismatch { .. }) => Ok(false),
            }
        }
        EffectRenderOp::RoughenEdges { grade } => {
            crate::roughen_edges::apply_roughen_edges_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::EyedropperFill { grade } => {
            crate::eyedropper_fill::apply_eyedropper_fill_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Twirl { grade } => crate::twirl::apply_twirl_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Offset { grade } => crate::offset::apply_offset_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::Convolution { grade } => {
            crate::convolution::apply_convolution_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::BrushStrokes { grade } => {
            // Surface jitter is keyed by absolute raster coordinates.
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::brush_strokes::apply_brush_strokes_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::Bevel { grade } => crate::bevel::apply_bevel_f32_controlled(
            working,
            region.width as usize,
            region.height as usize,
            grade,
            checkpoint,
        ),
        EffectRenderOp::Kaleidoscope { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::kaleidoscope::apply_kaleidoscope_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::MotionTile { grade } => {
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::motion_tile::apply_motion_tile_f32_controlled(
                working,
                region.width as usize,
                region.height as usize,
                grade,
                checkpoint,
            )
        }
        EffectRenderOp::Posterize { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply_rgb(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Mosaic { grade } => {
            // A tile-local origin would shift the grid and omit parts of edge blocks.
            if !region.is_full_frame() {
                return Ok(false);
            }
            crate::mosaic::apply_mosaic_f32_controlled(
                working,
                width as usize,
                height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Threshold { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply_rgb(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Tint { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply_rgb(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Vibrance { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply_rgb(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Tritone { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply_rgb(rgb))?;
            Ok(true)
        }
        EffectRenderOp::ColorEmboss { grade } => {
            crate::color_emboss::apply_color_emboss_f32_controlled(
                working,
                width as usize,
                height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::Emboss { grade } => crate::emboss::apply_emboss_f32_controlled(
            working,
            width as usize,
            height as usize,
            *grade,
            checkpoint,
        ),
        EffectRenderOp::DropShadow { grade } => {
            crate::drop_shadow::apply_drop_shadow_f32_controlled(
                working,
                width as usize,
                height as usize,
                *grade,
                checkpoint,
            )
        }
        EffectRenderOp::ChannelMixer { grade } => {
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::DirectionalBlur { length, direction_degrees } => {
            crate::directional_blur::apply_directional_blur_f32_controlled(
                working,
                width as usize,
                height as usize,
                *length,
                *direction_degrees,
                checkpoint,
            )
        }
        EffectRenderOp::ShiftChannels { grade } => {
            for chunk in working.chunks_mut(512) {
                checkpoint()?;
                for pixel in chunk {
                    if !crate::coverage::has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                        continue;
                    }
                    *pixel = grade.apply(*pixel);
                }
            }
            Ok(true)
        }
        EffectRenderOp::ChromaKey { keyer } => {
            for chunk in working.chunks_mut(256) {
                checkpoint()?;
                for pixel in chunk {
                    *pixel = [0.0, 0.0, 0.0, keyer.matte([pixel[0], pixel[1], pixel[2]])];
                }
            }
            Ok(true)
        }
        EffectRenderOp::ChromaKeyWorkbook { keyer } => {
            for chunk in working.chunks_mut(256) {
                checkpoint()?;
                for pixel in chunk {
                    *pixel = [0.0, 0.0, 0.0, keyer.selection(*pixel)];
                }
            }
            Ok(true)
        }
        EffectRenderOp::Qualifier { qualifier } => {
            crate::qualifier::apply_qualifier_rgba_f32_controlled(
                working.as_mut_slice(),
                width as usize,
                height as usize,
                qualifier,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::MattePreview { invert } => {
            crate::qualifier::apply_matte_preview_rgba_f32_controlled(
                working.as_mut_slice(),
                *invert,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::GaussianBlur { radius } => {
            let Some(radius) = valid_gaussian_radius(*radius) else {
                return Ok(false);
            };
            if radius > 1.0e-4 {
                gaussian_blur_rgba_f32_in_place_controlled(
                    working.as_mut_slice(),
                    width as usize,
                    height as usize,
                    radius,
                    checkpoint,
                )?;
            }
            Ok(true)
        }
        EffectRenderOp::GaussianBlurControlled { grade } => {
            if grade.radius() > 1.0e-4 {
                gaussian_blur_rgba_f32_in_place_controlled_by_grade(
                    working.as_mut_slice(),
                    width as usize,
                    height as usize,
                    *grade,
                    checkpoint,
                )?;
            }
            Ok(true)
        }
        EffectRenderOp::Sharpen { amount } => {
            let amount = amount.clamp(0.0, 2.0);
            if amount > 1.0e-4 {
                let blurred = gaussian_blur_rgba_f32_controlled(
                    working,
                    width as usize,
                    height as usize,
                    crate::effect::SHARPEN_BLUR_RADIUS_PIXELS,
                    checkpoint,
                )?;
                apply_unsharp_mask_f32_controlled(working, &blurred, amount, checkpoint)?;
            }
            Ok(true)
        }
        EffectRenderOp::Vignette { intensity, feather } => {
            let intensity = intensity.clamp(0.0, 1.0);
            if intensity > 1.0e-4 {
                apply_vignette_f32_region_controlled(
                    working, region, intensity, *feather, checkpoint,
                )?;
            }
            Ok(true)
        }
        EffectRenderOp::VignetteControlled { grade } => {
            crate::vignette::apply_vignette_f32_controlled(
                working.as_mut_slice(),
                region,
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ChromaticAberration { amount } => {
            if !region.is_complete_image() {
                return Ok(false);
            }
            let amount = amount.clamp(0.0, 1.0);
            if amount > 1.0e-4 {
                *working =
                    apply_chromatic_aberration_f32_controlled(working, region, amount, checkpoint)?;
            }
            Ok(true)
        }
        EffectRenderOp::PrismBlur { grade } => {
            // The design's FullFrame requirement makes non-full calls
            // unreachable in a planned graph; fail closed like the legacy op.
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::prism_blur::apply_prism_blur_f32_controlled(
                working.as_mut_slice(),
                width as usize,
                height as usize,
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ShadowHighlight { grade } => {
            // FullFrame requirement: a non-full region is unreachable in a
            // planned graph; fail closed like the legacy op.
            if !region.is_complete_image() {
                return Ok(false);
            }
            crate::shadow_highlight::apply_shadow_highlight_f32_controlled(
                working.as_mut_slice(),
                width as usize,
                height as usize,
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        // ShadowHighlightTemporal is intercepted and explicitly refused by the
        // region wrapper; this unary fallback never executes it.
        EffectRenderOp::ShadowHighlightTemporal { .. } => Ok(false),
        EffectRenderOp::ColorCompressor { grade } => {
            // COL-23 is a PixelLocal scalar point grade: every positive-
            // coverage pixel goes through the shared 4096-pixel checkpointed
            // helper (alpha gate, no scratch, no temporal read). The grade is
            // always non-identity here because the builder emits it only then.
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::GamutMapping { grade } => {
            // CMT-07 is a PixelLocal scalar point pipeline: every positive-
            // coverage pixel goes through the shared 4096-pixel checkpointed
            // helper (alpha gate, no scratch, no temporal read). The grade is
            // always non-identity here because the builder emits it only then.
            apply_point_grade_rgba_f32_controlled(working, checkpoint, |rgb| grade.apply(rgb))?;
            Ok(true)
        }
        EffectRenderOp::Grain { amount } => {
            let amount = amount.clamp(0.0, 1.0);
            if amount > 1.0e-4 {
                apply_grain_f32_region_controlled(working, region, amount, frame_seed, checkpoint)?;
            }
            Ok(true)
        }
        EffectRenderOp::FilmGrain { grade } => {
            crate::film_grain::apply_film_grain_f32_region_controlled(
                working.as_mut_slice(),
                region,
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Highlight { grade } => {
            crate::highlight::apply_highlight_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::LightLeak { grade } => {
            crate::light_leak::apply_light_leak_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                frame_seed,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ColorDifferenceKey { grade } => {
            crate::color_difference_key::apply_color_difference_key_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::CineonConverter { grade } => {
            crate::cineon_converter::apply_cineon_converter_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ChromaticAdaptation { grade } => {
            crate::chromatic_adaptation::apply_chromatic_adaptation_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::StarBurst { grade } => {
            crate::star_burst::apply_star_burst_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ColorSpaceTransform { grade } => {
            crate::color_space_transform::apply_color_space_transform_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::OcioColorSpaceTransform { .. } => Ok(false),
        EffectRenderOp::AcesTransform { grade } => {
            crate::aces_transform::apply_aces_transform_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::LightSweep { grade } => {
            crate::light_sweep::apply_light_sweep_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::SolidComposite { grade } => {
            crate::solid_composite::apply_solid_composite_f32_controlled(
                working, grade, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Shape { grade } => {
            crate::shape::apply_shape_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Beam { grade } => {
            crate::beam::apply_beam_f32_controlled(working, width, height, grade, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::Strobe { grade } => {
            crate::strobe::apply_strobe_f32_controlled(
                working,
                width as usize,
                height as usize,
                grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::Invert { channels, blend_with_original } => {
            for chunk in working.chunks_mut(4_096) {
                checkpoint()?;
                for pixel in chunk {
                    if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                        continue;
                    }
                    *pixel =
                        crate::invert::invert_rgba_f32(*pixel, *channels, *blend_with_original);
                }
            }
            checkpoint()?;
            Ok(true)
        }
        EffectRenderOp::BoxBlur { radius, iterations, direction, repeat_edge_pixels } => {
            crate::box_blur::apply_box_blur_f32_controlled(
                working,
                width as usize,
                height as usize,
                *radius,
                *iterations,
                *direction,
                *repeat_edge_pixels,
                checkpoint,
            )
        }
        EffectRenderOp::UnsharpMask { gain, radius, threshold } => {
            let Some(radius) = crate::unsharp_mask::unsharp_mask_kernel_radius(*radius) else {
                return Ok(false);
            };
            if *gain <= crate::unsharp_mask::MIN_EFFECTIVE_GAIN {
                return Ok(true);
            }
            let blurred = gaussian_blur_rgba_f32_controlled(
                working,
                width as usize,
                height as usize,
                radius,
                checkpoint,
            )?;
            crate::unsharp_mask::apply_unsharp_mask_f32(working, &blurred, *gain, *threshold);
            checkpoint()?;
            Ok(true)
        }
        EffectRenderOp::Crop { left, top, right, bottom } => {
            let Some(bounds) = normalized_crop_bounds(
                region.frame_width,
                region.frame_height,
                *left,
                *top,
                *right,
                *bottom,
            ) else {
                return Ok(false);
            };
            apply_crop_rgba_f32_region_controlled(working, region, bounds, checkpoint)?;
            Ok(true)
        }
        EffectRenderOp::CropControlled { grade } => {
            // Zoom resamples the whole kept rectangle into the output frame,
            // so a partial output region cannot produce complete pixels.
            if grade.zoom() && !region.is_full_frame() {
                return Ok(false);
            }
            crate::crop::apply_crop_f32_controlled(
                working.as_mut_slice(),
                region,
                *grade,
                checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::TemporalFrameBlend { .. }
        | EffectRenderOp::TemporalFrameResample { .. }
        | EffectRenderOp::TemporalGrain { .. }
        | EffectRenderOp::Deflicker { .. } => Ok(false),
        EffectRenderOp::Lut3D { lut, intensity, options } => {
            lut.apply_rgba_f32_in_place_with_options_controlled(
                working, *intensity, *options, checkpoint,
            )?;
            Ok(true)
        }
        EffectRenderOp::ColorProfileConverter { lut, sqrt_input } => {
            lut.apply_rgba_f32_with_input_shaping(working, 1.0, *sqrt_input, checkpoint)?;
            Ok(true)
        }
        // Mask path geometry is prepared by the region dispatcher so it can
        // distinguish a geometry error from an execution checkpoint.
        EffectRenderOp::MaskPathStroke { .. }
        | EffectRenderOp::Vegas { .. }
        | EffectRenderOp::ParticleSystem { .. }
        | EffectRenderOp::LightRays { .. }
        | EffectRenderOp::AdvancedLightning { .. }
        | EffectRenderOp::Paint { .. }
        | EffectRenderOp::Liquify { .. }
        | EffectRenderOp::DeadPixelFixer { .. }
        | EffectRenderOp::FilmDamage { .. }
        | EffectRenderOp::Custom { .. }
        | EffectRenderOp::LumaKeyMatte { .. }
        | EffectRenderOp::QualifierKeyer { .. }
        | EffectRenderOp::ThreeWayColor { .. }
        | EffectRenderOp::LumetriColor { .. } => Ok(false),
    }
}

#[derive(Debug, Clone, Copy)]
struct CropPixelBounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

fn normalized_crop_bounds(
    width: u32,
    height: u32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
) -> Option<CropPixelBounds> {
    if width == 0 || height == 0 || ![left, top, right, bottom].into_iter().all(f32::is_finite) {
        return None;
    }
    Some(CropPixelBounds {
        left: left.clamp(0.0, 1.0) * width as f32,
        top: top.clamp(0.0, 1.0) * height as f32,
        right: (1.0 - right.clamp(0.0, 1.0)) * width as f32,
        bottom: (1.0 - bottom.clamp(0.0, 1.0)) * height as f32,
    })
}

fn crop_contains(bounds: CropPixelBounds, x: f32, y: f32) -> bool {
    x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom
}

fn apply_crop_rgba8(pixels: &mut [u8], width: u32, bounds: CropPixelBounds) {
    let width = width as usize;
    for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let x = (index % width) as f32 + 0.5;
        let y = (index / width) as f32 + 0.5;
        if !crop_contains(bounds, x, y) {
            pixel.fill(0);
        }
    }
}

fn apply_crop_rgba_f32_region_controlled<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    bounds: CropPixelBounds,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let row_width = region.width as usize;
    for (local_y, row) in pixels.chunks_exact_mut(row_width).enumerate() {
        checkpoint()?;
        let y = region.y as f32 + local_y as f32 + 0.5;
        for (local_x, pixel) in row.iter_mut().enumerate() {
            let x = region.x as f32 + local_x as f32 + 0.5;
            if !crop_contains(bounds, x, y) {
                *pixel = [0.0; 4];
            }
        }
    }
    Ok(())
}

pub fn blend_adjustment_result(
    base: &[u8],
    processed: &[u8],
    width: u32,
    height: u32,
    opacity: f32,
    blend_policy: mondrian_core::EffectPassBlendPolicy,
    out: &mut Vec<u8>,
) {
    let required_len = width as usize * height as usize * 4;
    if out.len() != required_len {
        out.resize(required_len, 0);
    }

    let opacity = opacity.clamp(0.0, 1.0);
    if !has_positive_coverage(opacity)
        || base.len() != required_len
        || processed.len() != required_len
    {
        out.copy_from_slice(base);
        return;
    }

    let policy = blend_policy;
    for (i, ((base_px, processed_px), out_px)) in base
        .chunks_exact(4)
        .zip(processed.chunks_exact(4))
        .zip(out.chunks_exact_mut(4))
        .enumerate()
    {
        let blended = match policy {
            EffectPassBlendPolicy::Mix => {
                let left = std::array::from_fn(|channel| f32::from(base_px[channel]) / 255.0);
                let right = std::array::from_fn(|channel| f32::from(processed_px[channel]) / 255.0);
                if base_px == processed_px || opacity == 0.0 {
                    [base_px[0], base_px[1], base_px[2], base_px[3]]
                } else if opacity == 1.0 {
                    [
                        processed_px[0],
                        processed_px[1],
                        processed_px[2],
                        processed_px[3],
                    ]
                } else {
                    crate::coverage::mix_straight_rgba(left, right, opacity).map(unit_to_u8)
                }
            }
            EffectPassBlendPolicy::Blend(mode) => blend_rgba_pixel_seeded(
                [base_px[0], base_px[1], base_px[2], base_px[3]],
                [
                    processed_px[0],
                    processed_px[1],
                    processed_px[2],
                    processed_px[3],
                ],
                opacity,
                mode,
                i as u32,
            ),
        };
        out_px.copy_from_slice(&blended);
    }
}

pub fn blend_rgba_pixel(
    base_px: [u8; 4],
    blend_px: [u8; 4],
    opacity: f32,
    blend_mode: BlendMode,
) -> [u8; 4] {
    blend_rgba_pixel_seeded(base_px, blend_px, opacity, blend_mode, 0)
}

pub fn blend_rgba_pixel_seeded(
    base_px: [u8; 4],
    blend_px: [u8; 4],
    opacity: f32,
    blend_mode: BlendMode,
    dither_seed: u32,
) -> [u8; 4] {
    let opacity = opacity.clamp(0.0, 1.0);
    if !has_positive_coverage(opacity) {
        return base_px;
    }

    if blend_mode == BlendMode::Dissolve {
        let threshold = hash_u32(dither_seed) as f32 / u32::MAX as f32;
        if threshold > opacity {
            return base_px;
        }
        return blend_rgba_pixel_seeded(base_px, blend_px, 1.0, BlendMode::Normal, dither_seed);
    }

    let base_alpha = base_px[3] as f32 / 255.0;
    let blend_alpha = (blend_px[3] as f32 / 255.0) * opacity;
    if !has_positive_coverage(blend_alpha) {
        return base_px;
    }
    if !has_positive_coverage(base_alpha) {
        return [
            blend_px[0],
            blend_px[1],
            blend_px[2],
            unit_to_u8(blend_alpha),
        ];
    }

    let base_rgb = rgb_to_unit(&base_px);
    let blend_rgb = rgb_to_unit(&blend_px);
    let blended_rgb = blend_mode_rgb(blend_mode, base_rgb, blend_rgb);
    let out_alpha = blend_alpha + base_alpha * (1.0 - blend_alpha);
    if !has_positive_coverage(out_alpha) {
        return [0, 0, 0, 0];
    }

    let mut out = [0u8; 4];
    for channel in 0..3 {
        let premul = blended_rgb[channel] * blend_alpha
            + base_rgb[channel] * base_alpha * (1.0 - blend_alpha);
        out[channel] = unit_to_u8(premul / out_alpha);
    }
    out[3] = unit_to_u8(out_alpha);
    out
}

/// Blend one straight-alpha working-space `f32` RGBA pixel over another.
///
/// This mirrors the legacy RGBA8 blend semantics without quantizing the color
/// channels, so renderer float/linear paths can apply timeline blend modes
/// without crossing a temporary RGBA8 boundary.
pub fn blend_rgba_f32_pixel(
    base_px: [f32; 4],
    blend_px: [f32; 4],
    opacity: f32,
    blend_mode: BlendMode,
) -> [f32; 4] {
    blend_rgba_f32_pixel_seeded(base_px, blend_px, opacity, blend_mode, 0)
}

/// Blend one straight-alpha working-space `f32` RGBA pixel with a stable seed.
///
/// The seed is used by `BlendMode::Dissolve` to keep dither decisions stable
/// across preview/export paths that share the same frame and pixel identity.
pub fn blend_rgba_f32_pixel_seeded(
    base_px: [f32; 4],
    blend_px: [f32; 4],
    opacity: f32,
    blend_mode: BlendMode,
    dither_seed: u32,
) -> [f32; 4] {
    let opacity = opacity.clamp(0.0, 1.0);
    if !has_positive_coverage(opacity) {
        return base_px;
    }

    if blend_mode == BlendMode::Dissolve {
        let threshold = hash_u32(dither_seed) as f32 / u32::MAX as f32;
        if threshold > opacity {
            return base_px;
        }
        return blend_rgba_f32_pixel_seeded(base_px, blend_px, 1.0, BlendMode::Normal, dither_seed);
    }

    let base_alpha = base_px[3].clamp(0.0, 1.0);
    let blend_alpha = (blend_px[3] * opacity).clamp(0.0, 1.0);
    if !has_positive_coverage(blend_alpha) {
        return base_px;
    }
    if !has_positive_coverage(base_alpha) {
        return [blend_px[0], blend_px[1], blend_px[2], blend_alpha];
    }

    let base_rgb = [base_px[0], base_px[1], base_px[2]];
    let blend_rgb = [blend_px[0], blend_px[1], blend_px[2]];
    let blended_rgb = blend_mode_rgb(blend_mode, base_rgb, blend_rgb);
    let out_alpha = blend_alpha + base_alpha * (1.0 - blend_alpha);
    if !has_positive_coverage(out_alpha) {
        return [0.0, 0.0, 0.0, 0.0];
    }

    let mut out = [0.0f32; 4];
    for channel in 0..3 {
        let premul = blended_rgb[channel] * blend_alpha
            + base_rgb[channel] * base_alpha * (1.0 - blend_alpha);
        out[channel] = premul / out_alpha;
    }
    out[3] = out_alpha;
    out
}

fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846ca68b);
    x ^= x >> 16;
    x
}

pub fn apply_adjustment_pass(
    base: &[u8],
    width: u32,
    height: u32,
    params: AdjustmentLayerParams,
    opacity: f32,
    blend_policy: mondrian_core::EffectPassBlendPolicy,
    frame_seed: i64,
    out: &mut Vec<u8>,
) -> Result<(), EffectExecutionError> {
    let required_len = width as usize * height as usize * 4;
    if out.len() != required_len {
        out.resize(required_len, 0);
    }

    if required_len == 0 || base.len() != required_len {
        out.clear();
        return Ok(());
    }

    if !has_positive_coverage(opacity)
        || (blend_policy == EffectPassBlendPolicy::Mix && params.is_identity())
    {
        out.copy_from_slice(base);
        return Ok(());
    }

    let processed = apply_adjustment_layer(base, width, height, params, frame_seed)?;
    blend_adjustment_result(base, &processed, width, height, opacity, blend_policy, out);
    Ok(())
}

fn apply_primary_color_adjustments(buffer: &mut [u8], params: AdjustmentLayerParams) {
    let exposure_scale = 2.0f32.powf(params.exposure.clamp(-4.0, 4.0));
    let contrast = params.contrast.clamp(0.0, 3.0);
    let saturation = params.saturation.clamp(0.0, 3.0);
    let luma_coefficients = params.working_color_space.luminance_coefficients();
    const CONTRAST_PIVOT: f32 = 0.18;

    for px in buffer.chunks_exact_mut(4) {
        if px[3] == 0 {
            continue;
        }

        let mut rgb = rgb_to_unit(px);
        for channel in &mut rgb {
            *channel = (*channel * exposure_scale).clamp(0.0, 1.0);
            *channel = ((*channel - CONTRAST_PIVOT) * contrast + CONTRAST_PIVOT).clamp(0.0, 1.0);
        }

        let luma = dot3(rgb, luma_coefficients);
        rgb[0] = (luma + (rgb[0] - luma) * saturation).clamp(0.0, 1.0);
        rgb[1] = (luma + (rgb[1] - luma) * saturation).clamp(0.0, 1.0);
        rgb[2] = (luma + (rgb[2] - luma) * saturation).clamp(0.0, 1.0);

        px[0] = unit_to_u8(rgb[0]);
        px[1] = unit_to_u8(rgb[1]);
        px[2] = unit_to_u8(rgb[2]);
    }
}

fn apply_point_grade_rgba8(buffer: &mut [u8], grade: impl Fn([f32; 3]) -> [f32; 3]) {
    for pixel in buffer.chunks_exact_mut(4) {
        if pixel[3] == 0 {
            continue;
        }
        let rgb = grade(rgb_to_unit(pixel));
        pixel[0] = unit_to_u8(rgb[0]);
        pixel[1] = unit_to_u8(rgb[1]);
        pixel[2] = unit_to_u8(rgb[2]);
    }
}

fn apply_point_grade_rgba_f32_controlled<E>(
    buffer: &mut [[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
    grade: impl Fn([f32; 3]) -> [f32; 3],
) -> Result<(), E> {
    // Point grades are bandwidth bound: measured on a 1280x720 frame they run at
    // 300-890 MP/s, i.e. already at the single-thread DRAM stream rate, so
    // splitting the frame across cores buys nothing and the per-call thread
    // spawn costs more than it saves (channel mixer regressed 1.4 ms -> 3.1 ms).
    // The 4096-pixel chunks exist purely for cancellation checkpoints.
    for chunk in buffer.chunks_mut(4_096) {
        checkpoint()?;
        for pixel in chunk {
            if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                continue;
            }
            let rgb = grade([pixel[0], pixel[1], pixel[2]]);
            pixel[0] = rgb[0];
            pixel[1] = rgb[1];
            pixel[2] = rgb[2];
        }
    }
    checkpoint()
}

fn apply_primary_color_adjustments_f32_controlled<E>(
    buffer: &mut [[f32; 4]],
    params: AdjustmentLayerParams,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let exposure_scale = 2.0f32.powf(params.exposure.clamp(-4.0, 4.0));
    let contrast = params.contrast.clamp(0.0, 3.0);
    let saturation = params.saturation.clamp(0.0, 3.0);
    let luma_coefficients = params.working_color_space.luminance_coefficients();
    const CONTRAST_PIVOT: f32 = 0.18;

    for chunk in buffer.chunks_mut(4_096) {
        checkpoint()?;
        for px in chunk {
            if !has_positive_coverage(px[3]) {
                continue;
            }

            // A neutral pivot or luma round trip can erase small HDR channels.
            // Match the GPU point operation, including exact (not epsilon) identity.
            for channel in &mut px[..3] {
                *channel *= exposure_scale;
                if contrast != 1.0 {
                    *channel = (*channel - CONTRAST_PIVOT) * contrast + CONTRAST_PIVOT;
                }
            }
            if saturation != 1.0 {
                let luma = dot3([px[0], px[1], px[2]], luma_coefficients);
                for channel in &mut px[..3] {
                    *channel = luma + (*channel - luma) * saturation;
                }
            }
        }
    }
    checkpoint()
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn valid_gaussian_radius(radius: f32) -> Option<f32> {
    (radius.is_finite()
        && (0.0..=crate::effect::GAUSSIAN_BLUR_AUTHOR_MAX_RADIUS_PIXELS as f32).contains(&radius))
    .then_some(radius)
}

fn gaussian_blur_rgba8(input: &[u8], width: usize, height: usize, radius: f32) -> Vec<u8> {
    match crate::GaussianBlurGrade::new(radius, crate::BoxBlurDirection::HorizontalAndVertical, 1.0)
    {
        Ok(grade) => gaussian_blur_rgba8_controlled(input, width, height, grade),
        Err(_) => input.to_vec(),
    }
}

fn gaussian_blur_rgba8_controlled(
    input: &[u8],
    width: usize,
    height: usize,
    grade: crate::GaussianBlurGrade,
) -> Vec<u8> {
    let required_len = width.saturating_mul(height).saturating_mul(4);
    if grade.radius() <= 1.0e-4 || required_len == 0 || input.len() != required_len {
        return input.to_vec();
    }

    let float_input = input
        .chunks_exact(4)
        .map(|pixel| {
            [
                pixel[0] as f32 / 255.0,
                pixel[1] as f32 / 255.0,
                pixel[2] as f32 / 255.0,
                pixel[3] as f32 / 255.0,
            ]
        })
        .collect::<Vec<_>>();
    gaussian_blur_rgba_f32_by_grade(&float_input, width, height, grade)
        .into_iter()
        .flat_map(|pixel| pixel.map(unit_to_u8))
        .collect()
}

#[cfg(test)]
fn gaussian_blur_rgba_f32(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    radius: f32,
) -> Vec<[f32; 4]> {
    match gaussian_blur_rgba_f32_controlled(input, width, height, radius, &mut || {
        Ok::<(), Infallible>(())
    }) {
        Ok(output) => output,
        Err(never) => match never {},
    }
}

fn gaussian_blur_rgba_f32_by_grade(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: crate::GaussianBlurGrade,
) -> Vec<[f32; 4]> {
    match gaussian_blur_rgba_f32_controlled_by_grade(input, width, height, grade, &mut || {
        Ok::<(), Infallible>(())
    }) {
        Ok(output) => output,
        Err(never) => match never {},
    }
}

fn gaussian_blur_rgba_f32_controlled<E>(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    radius: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let Ok(grade) =
        crate::GaussianBlurGrade::new(radius, crate::BoxBlurDirection::HorizontalAndVertical, 1.0)
    else {
        checkpoint()?;
        return Ok(input.to_vec());
    };
    gaussian_blur_rgba_f32_controlled_by_grade(input, width, height, grade, checkpoint)
}

fn gaussian_blur_rgba_f32_controlled_by_grade<E>(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: crate::GaussianBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    checkpoint()?;
    let mut output = input.to_vec();
    checkpoint()?;
    gaussian_blur_rgba_f32_in_place_controlled_by_grade(
        output.as_mut_slice(),
        width,
        height,
        grade,
        checkpoint,
    )?;
    Ok(output)
}

fn gaussian_blur_rgba_f32_in_place_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    radius: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let Ok(grade) =
        crate::GaussianBlurGrade::new(radius, crate::BoxBlurDirection::HorizontalAndVertical, 1.0)
    else {
        checkpoint()?;
        return Ok(());
    };
    gaussian_blur_rgba_f32_in_place_controlled_by_grade(pixels, width, height, grade, checkpoint)
}

fn gaussian_blur_rgba_f32_in_place_controlled_by_grade<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: crate::GaussianBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    checkpoint()?;
    let radius = grade.radius();
    if radius <= 1.0e-4 || width == 0 || height == 0 || pixels.len() != width * height {
        return Ok(());
    }

    for chunk in pixels.chunks_mut(4_096) {
        checkpoint()?;
        for pixel in chunk {
            let alpha = pixel[3].clamp(0.0, 1.0);
            pixel[0] *= alpha;
            pixel[1] *= alpha;
            pixel[2] *= alpha;
            pixel[3] = alpha;
        }
    }
    let mut scratch = vec![[0.0; 4]; pixels.len()];
    checkpoint()?;

    let kernel = gaussian_fractional_box_kernel(radius);
    let repeat_edge_pixels = f64::from(grade.repeat_edge_pixels());
    let blurs_horizontal = !matches!(grade.direction(), crate::BoxBlurDirection::Vertical);
    let blurs_vertical = !matches!(grade.direction(), crate::BoxBlurDirection::Horizontal);
    let kernel_is_identity = kernel.whole_radius == 0 && kernel.edge_weight <= f32::EPSILON;
    for _ in 0..GAUSSIAN_BOX_PASS_COUNT {
        if kernel_is_identity {
            checkpoint()?;
            continue;
        }
        if blurs_horizontal {
            apply_fractional_box_axis_pass_controlled(
                pixels,
                &mut scratch,
                width,
                height,
                kernel,
                repeat_edge_pixels,
                GaussianBlurAxis::Horizontal,
                checkpoint,
            )?;
        }
        if blurs_vertical {
            if blurs_horizontal {
                apply_fractional_box_axis_pass_controlled(
                    &scratch,
                    pixels,
                    width,
                    height,
                    kernel,
                    repeat_edge_pixels,
                    GaussianBlurAxis::Vertical,
                    checkpoint,
                )?;
            } else {
                apply_fractional_box_axis_pass_controlled(
                    pixels,
                    &mut scratch,
                    width,
                    height,
                    kernel,
                    repeat_edge_pixels,
                    GaussianBlurAxis::Vertical,
                    checkpoint,
                )?;
                pixels.copy_from_slice(&scratch);
            }
        } else {
            pixels.copy_from_slice(&scratch);
        }
    }

    unpremultiply_rgba_controlled(pixels, checkpoint)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FractionalBoxKernel {
    pub(crate) whole_radius: usize,
    pub(crate) edge_weight: f32,
}

pub(crate) fn gaussian_fractional_box_kernel(radius: f32) -> FractionalBoxKernel {
    let sigma = radius / 3.0;
    let target_pass_variance = sigma * sigma / GAUSSIAN_BOX_PASS_COUNT as f32;
    let whole_radius = (((1.0 + 12.0 * target_pass_variance).sqrt() - 1.0) * 0.5).floor() as usize;
    let whole = whole_radius as f32;
    let whole_weight = whole.mul_add(2.0, 1.0);
    let whole_second_moment = whole * (whole + 1.0) * whole.mul_add(2.0, 1.0) / 3.0;
    let edge_distance = whole + 1.0;
    let denominator = 2.0 * (edge_distance * edge_distance - target_pass_variance);
    let edge_weight = if denominator > f32::EPSILON {
        ((target_pass_variance * whole_weight - whole_second_moment) / denominator).clamp(0.0, 1.0)
    } else {
        0.0
    };
    FractionalBoxKernel { whole_radius, edge_weight }
}

/// Exact one-axis input halo consumed by the current three-pass Gaussian
/// implementation.
///
/// ROI contracts call this same kernel function instead of approximating the
/// dependency from the author-facing radius. Fractional outer taps extend the
/// finite support even when their weight is below one.
pub(crate) fn gaussian_blur_input_halo(radius: f32) -> Option<u32> {
    let radius = valid_gaussian_radius(radius)?;
    if radius <= 1.0e-4 {
        return Some(0);
    }
    let kernel = gaussian_fractional_box_kernel(radius);
    if kernel.whole_radius == 0 && kernel.edge_weight <= f32::EPSILON {
        return Some(0);
    }
    let per_pass = kernel.whole_radius.checked_add(usize::from(kernel.edge_weight > 0.0))?;
    u32::try_from(per_pass.checked_mul(GAUSSIAN_BOX_PASS_COUNT)?).ok()
}

#[derive(Clone, Copy)]
enum GaussianBlurAxis {
    Horizontal,
    Vertical,
}

fn apply_fractional_box_axis_pass_controlled<E>(
    source: &[[f32; 4]],
    destination: &mut [[f32; 4]],
    width: usize,
    height: usize,
    kernel: FractionalBoxKernel,
    repeat_edge_pixels: f64,
    axis: GaussianBlurAxis,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let radius = kernel.whole_radius;
    let edge_weight = kernel.edge_weight;
    if radius == 0 && edge_weight <= f32::EPSILON {
        return checkpoint();
    }
    let edge_weight = f64::from(edge_weight);
    let (line_count, line_len, stride, line_step) = match axis {
        GaussianBlurAxis::Horizontal => (height, width, 1usize, width),
        GaussianBlurAxis::Vertical => (width, height, width, 1usize),
    };
    let last = (line_len - 1) as i64;
    let radius = radius as i64;

    // Keep the sliding accumulator wider than the stored frame. ROI execution
    // deliberately replaces pixels outside the exact finite halo with zero.
    // A Float32 accumulator can retain cancellation residue from those
    // irrelevant pixels and make a cropped result differ from the same pixels
    // in a full-frame execution. Float64 accumulation keeps that residue below
    // the final Float32 rounding threshold without changing the public working
    // precision or the admitted halo.
    let normalization =
        1.0 / (radius.saturating_mul(2).saturating_add(1) as f64 + 2.0 * edge_weight);
    for line in 0..line_count {
        checkpoint()?;
        let line_start = line * line_step;
        let mut sum = [0.0_f64; 4];
        if repeat_edge_pixels == 1.0 && radius < line_len as i64 {
            // The default path keeps the legacy operation order exactly.
            for offset in -radius..=radius {
                let sample = offset.clamp(0, last) as usize;
                add_rgba(&mut sum, source[line_start + sample * stride]);
            }
            for position in 0..line_len {
                let left_edge = position as i64 - radius - 1;
                let right_edge = position as i64 + radius + 1;
                let mut weighted = sum;
                let left = left_edge.clamp(0, last) as usize;
                let right = right_edge.clamp(0, last) as usize;
                add_scaled_rgba(
                    &mut weighted,
                    source[line_start + left * stride],
                    edge_weight,
                );
                add_scaled_rgba(
                    &mut weighted,
                    source[line_start + right * stride],
                    edge_weight,
                );
                destination[line_start + position * stride] =
                    weighted.map(|channel| (channel * normalization) as f32);
                let remove = left_edge + 1;
                let add = right_edge;
                let remove = remove.clamp(0, last) as usize;
                let add = add.clamp(0, last) as usize;
                subtract_rgba(&mut sum, source[line_start + remove * stride]);
                add_rgba(&mut sum, source[line_start + add * stride]);
            }
        } else {
            // Out-of-frame buckets interpolate between the nearest edge pixel
            // and transparent zero. Repeated boundary buckets are accumulated
            // once so that a huge radius never causes a radius-sized loop.
            if radius > 0 {
                add_scaled_rgba(
                    &mut sum,
                    source[line_start],
                    radius as f64 * repeat_edge_pixels,
                );
            }
            let last_in_frame = radius.min(last);
            for position in 0..=last_in_frame {
                add_rgba(&mut sum, source[line_start + position as usize * stride]);
            }
            if radius > last {
                add_scaled_rgba(
                    &mut sum,
                    source[line_start + last as usize * stride],
                    (radius - last) as f64 * repeat_edge_pixels,
                );
            }
            for position in 0..line_len {
                let position_i64 = position as i64;
                let left_edge = position_i64 - radius - 1;
                let right_edge = position_i64 + radius + 1;
                let mut weighted = sum;
                if left_edge < 0 {
                    add_scaled_rgba(
                        &mut weighted,
                        source[line_start],
                        edge_weight * repeat_edge_pixels,
                    );
                } else {
                    add_scaled_rgba(
                        &mut weighted,
                        source[line_start + left_edge as usize * stride],
                        edge_weight,
                    );
                }
                if right_edge > last {
                    add_scaled_rgba(
                        &mut weighted,
                        source[line_start + last as usize * stride],
                        edge_weight * repeat_edge_pixels,
                    );
                } else {
                    add_scaled_rgba(
                        &mut weighted,
                        source[line_start + right_edge as usize * stride],
                        edge_weight,
                    );
                }
                destination[line_start + position * stride] =
                    weighted.map(|channel| (channel * normalization) as f32);
                let remove = position_i64 - radius;
                if remove < 0 {
                    subtract_scaled_rgba(&mut sum, source[line_start], repeat_edge_pixels);
                } else {
                    subtract_rgba(&mut sum, source[line_start + remove as usize * stride]);
                }
                let add = position_i64 + radius + 1;
                if add > last {
                    add_scaled_rgba(
                        &mut sum,
                        source[line_start + last as usize * stride],
                        repeat_edge_pixels,
                    );
                } else {
                    add_rgba(&mut sum, source[line_start + add as usize * stride]);
                }
            }
        }
    }
    checkpoint()
}

fn add_rgba(sum: &mut [f64; 4], pixel: [f32; 4]) {
    for channel in 0..4 {
        sum[channel] += f64::from(pixel[channel]);
    }
}

fn add_scaled_rgba(sum: &mut [f64; 4], pixel: [f32; 4], scale: f64) {
    for channel in 0..4 {
        sum[channel] += f64::from(pixel[channel]) * scale;
    }
}

fn subtract_rgba(sum: &mut [f64; 4], pixel: [f32; 4]) {
    for channel in 0..4 {
        sum[channel] -= f64::from(pixel[channel]);
    }
}

fn subtract_scaled_rgba(sum: &mut [f64; 4], pixel: [f32; 4], scale: f64) {
    for channel in 0..4 {
        sum[channel] -= f64::from(pixel[channel]) * scale;
    }
}

fn unpremultiply_rgba_controlled<E>(
    pixels: &mut [[f32; 4]],
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for chunk in pixels.chunks_mut(4_096) {
        checkpoint()?;
        for pixel in chunk {
            *pixel = straight_rgba_from_premultiplied(*pixel);
        }
    }
    checkpoint()
}

fn apply_unsharp_mask_f32_controlled<E>(
    buffer: &mut [[f32; 4]],
    blurred: &[[f32; 4]],
    amount: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for (buffer_chunk, blurred_chunk) in buffer.chunks_mut(4_096).zip(blurred.chunks(4_096)) {
        checkpoint()?;
        for (pixel, softened) in buffer_chunk.iter_mut().zip(blurred_chunk) {
            if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                continue;
            }
            for channel in 0..3 {
                pixel[channel] += (pixel[channel] - softened[channel]) * amount;
            }
        }
    }
    checkpoint()
}

fn apply_vignette_f32_region_controlled<E>(
    buffer: &mut [[f32; 4]],
    region: EffectRasterRegion,
    intensity: f32,
    feather: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let width = region.width as usize;
    let height = region.height as usize;
    let center_x = region.frame_width.saturating_sub(1) as f32 * 0.5;
    let center_y = region.frame_height.saturating_sub(1) as f32 * 0.5;
    let feather = feather.clamp(0.05, 1.0);
    let inner = 1.0 - feather * 0.85;

    for y in 0..height {
        checkpoint()?;
        for x in 0..width {
            let pixel = &mut buffer[y * width + x];
            if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                continue;
            }
            let frame_x = region.x as f32 + x as f32;
            let frame_y = region.y as f32 + y as f32;
            let normalized_x = (frame_x - center_x) / center_x.max(1.0);
            let normalized_y = (frame_y - center_y) / center_y.max(1.0);
            let distance =
                (normalized_x * normalized_x + normalized_y * normalized_y).sqrt().min(1.0);
            let gain = 1.0 - smoothstep(inner, 1.0, distance) * intensity;
            pixel[0] *= gain;
            pixel[1] *= gain;
            pixel[2] *= gain;
        }
    }
    checkpoint()
}

fn apply_chromatic_aberration_f32_controlled<E>(
    input: &[[f32; 4]],
    region: EffectRasterRegion,
    amount: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let mut output = input.to_vec();
    checkpoint()?;
    let width = region.width as usize;
    let height = region.height as usize;
    let center_x = region.frame_width.saturating_sub(1) as f32 * 0.5;
    let center_y = region.frame_height.saturating_sub(1) as f32 * 0.5;
    let maximum_shift = amount * 5.0;

    for y in 0..height {
        checkpoint()?;
        for x in 0..width {
            let index = y * width + x;
            if !has_positive_coverage(input[index][3].clamp(0.0, 1.0)) {
                continue;
            }
            let dx = region.x as f32 + x as f32 - center_x;
            let dy = region.y as f32 + y as f32 - center_y;
            let distance = ((dx * dx + dy * dy).sqrt() / center_x.max(center_y).max(1.0)).min(1.0);
            let shift = maximum_shift * distance;
            output[index][0] = sample_premultiplied_channel_f32(
                input,
                width,
                height,
                x as f32 + shift,
                y as f32,
                0,
            );
            output[index][1] =
                sample_premultiplied_channel_f32(input, width, height, x as f32, y as f32, 1);
            output[index][2] = sample_premultiplied_channel_f32(
                input,
                width,
                height,
                x as f32 - shift,
                y as f32,
                2,
            );
        }
    }
    checkpoint()?;
    Ok(output)
}

fn sample_premultiplied_channel_f32(
    input: &[[f32; 4]],
    width: usize,
    height: usize,
    x: f32,
    y: f32,
    channel: usize,
) -> f32 {
    let x = x.clamp(0.0, width.saturating_sub(1) as f32);
    let y = y.clamp(0.0, height.saturating_sub(1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width.saturating_sub(1));
    let y1 = (y0 + 1).min(height.saturating_sub(1));
    let fraction_x = x - x0 as f32;
    let fraction_y = y - y0 as f32;
    let sample = |sample_x: usize, sample_y: usize| {
        let pixel = input[sample_y * width + sample_x];
        let alpha = pixel[3].clamp(0.0, 1.0);
        (pixel[channel] * alpha, alpha)
    };
    let (top_left, alpha_top_left) = sample(x0, y0);
    let (top_right, alpha_top_right) = sample(x1, y0);
    let (bottom_left, alpha_bottom_left) = sample(x0, y1);
    let (bottom_right, alpha_bottom_right) = sample(x1, y1);
    let interpolate = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let premultiplied = interpolate(
        interpolate(top_left, top_right, fraction_x),
        interpolate(bottom_left, bottom_right, fraction_x),
        fraction_y,
    );
    let alpha = interpolate(
        interpolate(alpha_top_left, alpha_top_right, fraction_x),
        interpolate(alpha_bottom_left, alpha_bottom_right, fraction_x),
        fraction_y,
    );
    if has_positive_coverage(alpha) {
        premultiplied / alpha
    } else {
        0.0
    }
}

fn apply_grain_f32_region_controlled<E>(
    buffer: &mut [[f32; 4]],
    region: EffectRasterRegion,
    amount: f32,
    frame_seed: i64,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    let width = region.width as usize;
    let height = region.height as usize;
    for y in 0..height {
        checkpoint()?;
        for x in 0..width {
            let pixel = &mut buffer[y * width + x];
            if !has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
                continue;
            }
            let noise = grain_noise(
                (region.x + x as i64) as u32,
                (region.y + y as i64) as u32,
                frame_seed,
            ) * amount
                * 0.18;
            pixel[0] += noise;
            pixel[1] += noise;
            pixel[2] += noise;
        }
    }
    checkpoint()
}

fn box_blur_rgb(input: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    if radius == 0 || width == 0 || height == 0 {
        return input.to_vec();
    }

    let mut horizontal = input.to_vec();
    let mut output = input.to_vec();

    for y in 0..height {
        for channel in 0..3 {
            let mut sum = 0u32;
            let mut count = 0u32;
            for dx in 0..=radius.min(width.saturating_sub(1)) {
                sum += input[(y * width + dx) * 4 + channel] as u32;
                count += 1;
            }

            for x in 0..width {
                horizontal[(y * width + x) * 4 + channel] = (sum / count.max(1)) as u8;
                let remove_x = x.saturating_sub(radius);
                let add_x = x + radius + 1;
                if x >= radius {
                    sum = sum.saturating_sub(input[(y * width + remove_x) * 4 + channel] as u32);
                    count = count.saturating_sub(1);
                }
                if add_x < width {
                    sum += input[(y * width + add_x) * 4 + channel] as u32;
                    count += 1;
                }
            }
        }
    }

    for x in 0..width {
        for channel in 0..3 {
            let mut sum = 0u32;
            let mut count = 0u32;
            for dy in 0..=radius.min(height.saturating_sub(1)) {
                sum += horizontal[(dy * width + x) * 4 + channel] as u32;
                count += 1;
            }

            for y in 0..height {
                output[(y * width + x) * 4 + channel] = (sum / count.max(1)) as u8;
                let remove_y = y.saturating_sub(radius);
                let add_y = y + radius + 1;
                if y >= radius {
                    sum =
                        sum.saturating_sub(horizontal[(remove_y * width + x) * 4 + channel] as u32);
                    count = count.saturating_sub(1);
                }
                if add_y < height {
                    sum += horizontal[(add_y * width + x) * 4 + channel] as u32;
                    count += 1;
                }
            }
        }
    }

    for (src_px, out_px) in input.chunks_exact(4).zip(output.chunks_exact_mut(4)) {
        out_px[3] = src_px[3];
    }
    output
}

fn apply_unsharp_mask(buffer: &mut [u8], blurred: &[u8], amount: f32) {
    for (px, blur_px) in buffer.chunks_exact_mut(4).zip(blurred.chunks_exact(4)) {
        if px[3] == 0 {
            continue;
        }
        for channel in 0..3 {
            let original = px[channel] as f32 / 255.0;
            let softened = blur_px[channel] as f32 / 255.0;
            let enhanced = (original + (original - softened) * amount).clamp(0.0, 1.0);
            px[channel] = unit_to_u8(enhanced);
        }
    }
}

fn apply_chromatic_aberration(input: &[u8], width: usize, height: usize, amount: f32) -> Vec<u8> {
    let mut output = input.to_vec();
    let cx = (width.saturating_sub(1)) as f32 * 0.5;
    let cy = (height.saturating_sub(1)) as f32 * 0.5;
    let max_shift = 1.0 + amount * 4.0;

    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            if input[idx + 3] == 0 {
                continue;
            }

            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = ((dx * dx + dy * dy).sqrt() / cx.max(cy).max(1.0)).clamp(0.0, 1.0);
            let shift = max_shift * dist;
            let rx = sample_channel(input, width, height, x as f32 + shift, y as f32, 0);
            let gx = sample_channel(input, width, height, x as f32, y as f32, 1);
            let bx = sample_channel(input, width, height, x as f32 - shift, y as f32, 2);
            output[idx] = rx;
            output[idx + 1] = gx;
            output[idx + 2] = bx;
        }
    }

    output
}

fn apply_vignette(buffer: &mut [u8], width: usize, height: usize, params: AdjustmentLayerParams) {
    let cx = (width.saturating_sub(1)) as f32 * 0.5;
    let cy = (height.saturating_sub(1)) as f32 * 0.5;
    let feather = params.vignette_feather.clamp(0.05, 1.0);
    let inner = 1.0 - feather * 0.85;
    let intensity = params.vignette_intensity.clamp(0.0, 1.0);

    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            if buffer[idx + 3] == 0 {
                continue;
            }

            let nx = (x as f32 - cx) / cx.max(1.0);
            let ny = (y as f32 - cy) / cy.max(1.0);
            let dist = (nx * nx + ny * ny).sqrt().clamp(0.0, 1.0);
            let edge = smoothstep(inner, 1.0, dist);
            let gain = 1.0 - edge * intensity;
            buffer[idx] = unit_to_u8((buffer[idx] as f32 / 255.0) * gain);
            buffer[idx + 1] = unit_to_u8((buffer[idx + 1] as f32 / 255.0) * gain);
            buffer[idx + 2] = unit_to_u8((buffer[idx + 2] as f32 / 255.0) * gain);
        }
    }
}

fn apply_grain(buffer: &mut [u8], width: usize, height: usize, amount: f32, frame_seed: i64) {
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            if buffer[idx + 3] == 0 {
                continue;
            }
            let noise = grain_noise(x as u32, y as u32, frame_seed) * amount * 0.18;
            for channel in 0..3 {
                let value = (buffer[idx + channel] as f32 / 255.0 + noise).clamp(0.0, 1.0);
                buffer[idx + channel] = unit_to_u8(value);
            }
        }
    }
}

pub(crate) fn blend_mode_rgb(mode: BlendMode, base: [f32; 3], blend: [f32; 3]) -> [f32; 3] {
    match mode {
        BlendMode::Hue => set_lum(set_sat(blend, sat(base)), lum(base)),
        BlendMode::Saturation => set_lum(set_sat(base, sat(blend)), lum(base)),
        BlendMode::Color => set_lum(blend, lum(base)),
        BlendMode::Luminosity => set_lum(base, lum(blend)),
        BlendMode::DarkerColor => {
            if lum(blend) < lum(base) {
                blend
            } else {
                base
            }
        }
        BlendMode::LighterColor => {
            if lum(blend) > lum(base) {
                blend
            } else {
                base
            }
        }
        _ => [
            blend_mode_channel(mode, base[0], blend[0]),
            blend_mode_channel(mode, base[1], blend[1]),
            blend_mode_channel(mode, base[2], blend[2]),
        ],
    }
}

pub(crate) fn blend_mode_channel(mode: BlendMode, base: f32, blend: f32) -> f32 {
    match mode {
        BlendMode::Normal | BlendMode::Dissolve => blend,
        BlendMode::Multiply => base * blend,
        BlendMode::Screen => 1.0 - (1.0 - base) * (1.0 - blend),
        BlendMode::Overlay => {
            if base <= 0.5 {
                2.0 * base * blend
            } else {
                1.0 - 2.0 * (1.0 - base) * (1.0 - blend)
            }
        }
        BlendMode::Darken => base.min(blend),
        BlendMode::Lighten => base.max(blend),
        BlendMode::ColorDodge => {
            if blend >= 0.999 {
                1.0
            } else {
                (base / (1.0 - blend)).clamp(0.0, 1.0)
            }
        }
        BlendMode::ColorBurn => {
            if blend <= 0.001 {
                0.0
            } else {
                (1.0 - (1.0 - base) / blend).clamp(0.0, 1.0)
            }
        }
        BlendMode::HardLight => {
            if blend <= 0.5 {
                2.0 * base * blend
            } else {
                1.0 - 2.0 * (1.0 - base) * (1.0 - blend)
            }
        }
        BlendMode::SoftLight => {
            if blend <= 0.5 {
                base - (1.0 - 2.0 * blend) * base * (1.0 - base)
            } else {
                let d = if base <= 0.25 {
                    ((16.0 * base - 12.0) * base + 4.0) * base
                } else {
                    base.sqrt()
                };
                base + (2.0 * blend - 1.0) * (d - base)
            }
        }
        BlendMode::Difference => (base - blend).abs(),
        BlendMode::Exclusion => base + blend - 2.0 * base * blend,
        BlendMode::LinearDodge => (base + blend).clamp(0.0, 1.0),
        BlendMode::Subtract => (base - blend).clamp(0.0, 1.0),
        BlendMode::Divide => {
            if blend <= 0.001 {
                1.0
            } else {
                (base / blend).clamp(0.0, 1.0)
            }
        }
        BlendMode::LinearBurn => (base + blend - 1.0).clamp(0.0, 1.0),
        BlendMode::VividLight => {
            if blend <= 0.5 {
                if blend <= 0.001 {
                    0.0
                } else {
                    (1.0 - (1.0 - base) / (2.0 * blend)).clamp(0.0, 1.0)
                }
            } else if blend >= 0.999 {
                1.0
            } else {
                (base / (2.0 * (1.0 - blend))).clamp(0.0, 1.0)
            }
        }
        BlendMode::LinearLight => (base + 2.0 * blend - 1.0).clamp(0.0, 1.0),
        BlendMode::PinLight => {
            if blend <= 0.5 {
                base.min(2.0 * blend)
            } else {
                base.max(2.0 * (blend - 0.5))
            }
        }
        BlendMode::HardMix => {
            if base + blend < 1.0 {
                0.0
            } else {
                1.0
            }
        }
        // Non-separable modes handled in blend_mode_rgb, unreachable here
        BlendMode::Hue
        | BlendMode::Saturation
        | BlendMode::Color
        | BlendMode::Luminosity
        | BlendMode::DarkerColor
        | BlendMode::LighterColor => blend,
    }
}

pub(crate) fn lum(c: [f32; 3]) -> f32 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 {
        let span = l - n;
        if span <= 0.0 {
            return [l.clamp(0.0, 1.0); 3];
        }
        let t = l / span;
        [
            (l + (c[0] - l) * t),
            (l + (c[1] - l) * t),
            (l + (c[2] - l) * t),
        ]
    } else if x > 1.0 {
        let span = x - l;
        if span <= 0.0 {
            return [l.clamp(0.0, 1.0); 3];
        }
        let t = (1.0 - l) / span;
        [
            (l + (c[0] - l) * t),
            (l + (c[1] - l) * t),
            (l + (c[2] - l) * t),
        ]
    } else {
        c
    }
}

fn set_lum(c: [f32; 3], target_lum: f32) -> [f32; 3] {
    // A neutral color has no chroma to preserve. Shifting it arithmetically
    // can round just outside the gamut, leaving a zero span for clipping.
    if c[0] == c[1] && c[1] == c[2] {
        return [target_lum.clamp(0.0, 1.0); 3];
    }
    let d = target_lum - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

pub(crate) fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

pub(crate) fn set_sat(c: [f32; 3], target_sat: f32) -> [f32; 3] {
    let mut result = c;
    let mut idx: [usize; 3] = [0, 1, 2];
    idx.sort_by(|&a, &b| c[a].partial_cmp(&c[b]).unwrap_or(std::cmp::Ordering::Equal));
    let min_ch = idx[0];
    let mid_ch = idx[1];
    let max_ch = idx[2];
    if c[max_ch] > c[min_ch] {
        result[mid_ch] = (c[mid_ch] - c[min_ch]) * target_sat / (c[max_ch] - c[min_ch]);
        result[max_ch] = target_sat;
        result[min_ch] = 0.0;
    } else {
        result = [0.0, 0.0, 0.0];
    }
    result
}

fn rgb_to_unit(px: &[u8]) -> [f32; 3] {
    [
        px[0] as f32 / 255.0,
        px[1] as f32 / 255.0,
        px[2] as f32 / 255.0,
    ]
}

pub(crate) fn unit_to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1.0e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn grain_noise(x: u32, y: u32, frame_seed: i64) -> f32 {
    let mut value = x
        .wrapping_mul(1973)
        .wrapping_add(y.wrapping_mul(9277))
        .wrapping_add((frame_seed as u32).wrapping_mul(26699))
        .wrapping_add(0x68bc_21eb);
    value ^= value << 13;
    value ^= value >> 17;
    value ^= value << 5;
    (value as f32 / u32::MAX as f32) * 2.0 - 1.0
}

fn sample_channel(input: &[u8], width: usize, height: usize, x: f32, y: f32, channel: usize) -> u8 {
    let sx = x.round().clamp(0.0, width.saturating_sub(1) as f32) as usize;
    let sy = y.round().clamp(0.0, height.saturating_sub(1) as f32) as usize;
    input[(sy * width + sx) * 4 + channel]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_reference_effect_graph, EffectGraphNode, EffectGraphNodeId, EffectGraphNodeKind,
        EffectRenderGraph, EffectRenderPlan,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[test]
    fn identity_adjustment_leaves_frame_unchanged() {
        let input = vec![32, 64, 96, 255, 12, 24, 36, 255];
        let output = apply_adjustment_layer(&input, 2, 1, AdjustmentLayerParams::default(), 0)
            .expect("identity adjustment");
        assert_eq!(output, input);
    }

    #[test]
    fn normal_blend_with_full_opacity_uses_processed_pixels() {
        let base = vec![10, 20, 30, 255];
        let processed = vec![200, 150, 100, 255];
        let mut out = Vec::new();
        blend_adjustment_result(
            &base,
            &processed,
            1,
            1,
            1.0,
            mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Normal),
            &mut out,
        );
        assert_eq!(out, processed);
    }

    #[test]
    fn multiply_blend_darkens_pixels() {
        let base = vec![128, 128, 128, 255];
        let processed = vec![128, 64, 255, 255];
        let mut out = Vec::new();
        blend_adjustment_result(
            &base,
            &processed,
            1,
            1,
            1.0,
            mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Multiply),
            &mut out,
        );
        assert!(out[0] < base[0]);
        assert!(out[1] < base[1]);
        assert_eq!(out[3], 255);
    }

    #[test]
    fn f32_pixel_blend_matches_rgba8_multiply_semantics() {
        let base_u8 = [128, 96, 64, 255];
        let blend_u8 = [64, 192, 128, 255];
        let rgba8 = blend_rgba_pixel_seeded(base_u8, blend_u8, 0.75, BlendMode::Multiply, 0);
        let f32 = blend_rgba_f32_pixel(
            [
                base_u8[0] as f32 / 255.0,
                base_u8[1] as f32 / 255.0,
                base_u8[2] as f32 / 255.0,
                base_u8[3] as f32 / 255.0,
            ],
            [
                blend_u8[0] as f32 / 255.0,
                blend_u8[1] as f32 / 255.0,
                blend_u8[2] as f32 / 255.0,
                blend_u8[3] as f32 / 255.0,
            ],
            0.75,
            BlendMode::Multiply,
        );

        for channel in 0..4 {
            let actual = (f32[channel].clamp(0.0, 1.0) * 255.0).round() as u8;
            assert!((actual as i16 - rgba8[channel] as i16).abs() <= 1);
        }
    }

    #[test]
    fn normal_source_over_preserves_sixteen_bit_and_smaller_positive_coverage() {
        fn f64_reference(base: [f32; 4], source: [f32; 4], opacity: f32) -> [f64; 4] {
            let base_alpha = f64::from(base[3].clamp(0.0, 1.0));
            let source_alpha =
                f64::from(source[3].clamp(0.0, 1.0)) * f64::from(opacity.clamp(0.0, 1.0));
            let alpha = source_alpha + base_alpha * (1.0 - source_alpha);
            if alpha == 0.0 {
                return [0.0; 4];
            }
            [
                (f64::from(source[0]) * source_alpha
                    + f64::from(base[0]) * base_alpha * (1.0 - source_alpha))
                    / alpha,
                (f64::from(source[1]) * source_alpha
                    + f64::from(base[1]) * base_alpha * (1.0 - source_alpha))
                    / alpha,
                (f64::from(source[2]) * source_alpha
                    + f64::from(base[2]) * base_alpha * (1.0 - source_alpha))
                    / alpha,
                alpha,
            ]
        }

        let corpus = [
            ([0.0; 4], [1.25, -0.25, 0.5, 1.0 / 65_535.0], 1.0),
            (
                [0.2, 0.4, 0.6, 1.0 / 32_768.0],
                [1.5, -0.5, 0.125, 1.0 / 65_535.0],
                0.375,
            ),
            ([0.1, 0.3, 0.7, 1.0], [2.0, -1.0, 0.5, 1.0], 1.0e-8),
        ];

        for (base, source, opacity) in corpus {
            let actual = blend_rgba_f32_pixel(base, source, opacity, BlendMode::Normal);
            let expected = f64_reference(base, source, opacity);
            for channel in 0..4 {
                let error = (f64::from(actual[channel]) - expected[channel]).abs();
                assert!(
                    error <= 8.0 * f64::from(f32::EPSILON) * expected[channel].abs().max(1.0),
                    "channel {channel}: expected {}, got {}, error {error}",
                    expected[channel],
                    actual[channel]
                );
            }
        }
    }

    #[test]
    fn repeated_sixteen_bit_edges_accumulate_instead_of_disappearing() {
        const LAYERS: usize = 4_096;
        let edge_alpha = 1.0 / 65_535.0;
        let source = [1.25, -0.25, 0.5, edge_alpha];
        let mut actual = [0.0; 4];
        for _ in 0..LAYERS {
            actual = blend_rgba_f32_pixel(actual, source, 1.0, BlendMode::Normal);
        }

        let expected_alpha = 1.0 - (1.0 - f64::from(edge_alpha)).powi(LAYERS as i32);
        assert!((f64::from(actual[3]) - expected_alpha).abs() <= 2.0e-5);
        for channel in 0..3 {
            assert!((actual[channel] - source[channel]).abs() <= 2.0e-5);
        }
        assert!(
            actual[3] > 0.06,
            "positive edges must accumulate: {actual:?}"
        );
    }

    #[test]
    fn dissolve_gates_full_source_over_instead_of_squaring_opacity() {
        let base_u8 = [0, 0, 0, 255];
        let blend_u8 = [255, 0, 0, 128];
        let expected_u8 = blend_rgba_pixel_seeded(base_u8, blend_u8, 1.0, BlendMode::Normal, 0);
        let dissolved_u8 = blend_rgba_pixel_seeded(base_u8, blend_u8, 0.5, BlendMode::Dissolve, 0);

        let base_f32 = [0.0, 0.0, 0.0, 1.0];
        let blend_f32 = [2.0, -0.25, 0.5, 0.5];
        let expected_f32 =
            blend_rgba_f32_pixel_seeded(base_f32, blend_f32, 1.0, BlendMode::Normal, 0);
        let dissolved_f32 =
            blend_rgba_f32_pixel_seeded(base_f32, blend_f32, 0.5, BlendMode::Dissolve, 0);

        assert_eq!(dissolved_u8, expected_u8);
        assert_eq!(dissolved_f32, expected_f32);
        assert_eq!(dissolved_u8[3], 255);
        assert!((dissolved_f32[0] - 1.0).abs() <= f32::EPSILON);
        assert!((dissolved_f32[1] + 0.125).abs() <= f32::EPSILON);
        assert!((dissolved_f32[3] - 1.0).abs() <= f32::EPSILON);
    }

    #[test]
    fn apply_adjustment_pass_blends_from_base_to_adjusted() {
        let base = vec![200, 40, 20, 255];
        let mut out = Vec::new();

        apply_adjustment_pass(
            &base,
            1,
            1,
            AdjustmentLayerParams { exposure: -2.0, ..AdjustmentLayerParams::default() },
            0.5,
            mondrian_core::EffectPassBlendPolicy::Blend(BlendMode::Normal),
            0,
            &mut out,
        )
        .expect("apply adjustment pass");

        assert_eq!(out[3], 255);
        assert!(out[0] < base[0]);
        assert!(out[0] > 0);
    }

    #[test]
    fn neutral_primary_controls_preserve_dark_channels_beside_hdr_highlights() {
        let source = [1.0 / 16384.0, 4096.0, -1.0 / 32768.0, 0.25];
        let shadow = [1.0e-10, -1.0e-10, 0.0, 1.0];
        let hidden = [0.5, 3.0, -1.0, 0.0];
        for exposure in [0.0_f32, 1.0, -1.0] {
            let mut pixels = vec![source, shadow, hidden];
            assert!(apply_render_op_f32(
                &mut pixels,
                3,
                1,
                &EffectRenderOp::ColorAdjust {
                    exposure,
                    contrast: 1.0,
                    saturation: 1.0,
                    working_color_space: WorkingColorSpace::LinearRec709,
                },
                0,
            ));
            let gain = exposure.exp2();
            for (actual, [r, g, b, a]) in pixels[..2].iter().zip([source, shadow]) {
                assert_eq!(*actual, [r * gain, g * gain, b * gain, a]);
            }
            assert_eq!(pixels[2], hidden);
        }
    }

    #[test]
    fn primary_color_uses_sequence_luminance_and_scene_linear_contrast_pivot() {
        let source = [0.7, 0.2, 0.05, 0.8];
        let mut rec2020 = vec![source];
        assert!(apply_render_op_f32(
            &mut rec2020,
            1,
            1,
            &EffectRenderOp::ColorAdjust {
                exposure: 0.0,
                contrast: 1.0,
                saturation: 0.0,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
            0,
        ));
        let coefficients = WorkingColorSpace::LinearRec2020.luminance_coefficients();
        let expected_luminance =
            source[0] * coefficients[0] + source[1] * coefficients[1] + source[2] * coefficients[2];
        for channel in rec2020[0].iter().take(3) {
            assert!((*channel - expected_luminance).abs() <= 1.0e-6);
        }
        assert_eq!(rec2020[0][3], source[3]);

        let mut pivot = vec![[0.18, 0.18, 0.18, 1.0]];
        assert!(apply_render_op_f32(
            &mut pivot,
            1,
            1,
            &EffectRenderOp::ColorAdjust {
                exposure: 0.0,
                contrast: 2.5,
                saturation: 1.0,
                working_color_space: WorkingColorSpace::LinearRec2020,
            },
            0,
        ));
        for channel in pivot[0].iter().take(3) {
            assert!((*channel - 0.18).abs() <= 1.0e-6);
        }
    }

    #[test]
    fn large_gaussian_radius_is_executed_instead_of_clamped_to_legacy_limit() {
        const WIDTH: usize = 401;
        let mut impulse = vec![[0.0; 4]; WIDTH];
        impulse[WIDTH / 2] = [1.0, 0.0, 0.0, 1.0];

        let legacy_limit = gaussian_blur_rgba_f32(&impulse, WIDTH, 1, 24.0);
        let large = gaussian_blur_rgba_f32(&impulse, WIDTH, 1, 100.0);
        let sample = WIDTH / 2 + 50;

        assert!(legacy_limit[sample][3].abs() <= 1.0e-8);
        assert!(
            large[sample][3] > legacy_limit[sample][3].abs() * 100.0,
            "a 100 px authored radius must contribute beyond the old 24 px support"
        );
        assert!((large[sample][0] - 1.0).abs() <= 1.0e-5);
    }

    #[test]
    fn gaussian_radius_is_continuous_across_the_removed_legacy_threshold() {
        const WIDTH: usize = 201;
        let mut impulse = vec![[0.0; 4]; WIDTH];
        impulse[WIDTH / 2] = [1.0, 0.0, 0.0, 1.0];

        let before = gaussian_blur_rgba_f32(&impulse, WIDTH, 1, 23.99);
        let after = gaussian_blur_rgba_f32(&impulse, WIDTH, 1, 24.01);
        let maximum_delta = before
            .iter()
            .zip(after.iter())
            .map(|(left, right)| (left[3] - right[3]).abs())
            .fold(0.0f32, f32::max);

        assert!(
            maximum_delta < 1.0e-3,
            "animated blur radius must not cross an implementation discontinuity: {maximum_delta}"
        );
    }

    #[test]
    fn gaussian_blur_uses_premultiplied_alpha_without_transparent_color_contamination() {
        let input = vec![
            [0.0, 1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        let output = gaussian_blur_rgba_f32(&input, 3, 1, 1.0);

        for pixel in output {
            if pixel[3] > 1.0e-6 {
                assert!((pixel[0] - 1.0).abs() <= 1.0e-5);
                assert!(pixel[1].abs() <= 1.0e-5);
                assert!(pixel[2].abs() <= 1.0e-5);
            }
        }
    }

    #[test]
    fn large_gaussian_radius_preserves_a_constant_field() {
        let input = vec![[1.75, 0.25, -0.5, 0.4]; 37 * 11];
        let output = gaussian_blur_rgba_f32(&input, 37, 11, 200.0);

        for pixel in output {
            for (actual, expected) in pixel.into_iter().zip([1.75, 0.25, -0.5, 0.4]) {
                assert!((actual - expected).abs() <= 2.0e-4);
            }
        }
    }

    #[test]
    fn gaussian_execution_rejects_values_outside_the_author_contract() {
        let mut rgba8 = vec![0, 0, 0, 255];
        let error = apply_render_op(
            &mut rgba8,
            1,
            1,
            &EffectRenderOp::GaussianBlur { radius: 30001.0 },
            0,
        )
        .expect_err("out-of-contract radius must fail closed");
        assert_eq!(
            error,
            EffectExecutionError::InvalidRenderParameter {
                op: "gaussian_blur",
                parameter: "radius",
            }
        );

        let mut float = vec![[0.0, 0.0, 0.0, 1.0]];
        assert!(!apply_render_op_f32(
            &mut float,
            1,
            1,
            &EffectRenderOp::GaussianBlur { radius: f32::NAN },
            0,
        ));
    }

    fn gaussian_test_grade(
        radius: f32,
        direction: crate::BoxBlurDirection,
        repeat_edge_pixels: f32,
    ) -> crate::GaussianBlurGrade {
        crate::GaussianBlurGrade::new(radius, direction, repeat_edge_pixels)
            .expect("valid Gaussian blur test grade")
    }

    #[test]
    fn gaussian_controlled_directions_spread_only_along_selected_axes() {
        const WIDTH: usize = 7;
        const HEIGHT: usize = 7;
        const CENTER: usize = HEIGHT / 2 * WIDTH + WIDTH / 2;
        let mut input = vec![[0.0_f32; 4]; WIDTH * HEIGHT];
        input[CENTER] = [0.8, 0.25, 0.5, 1.0];
        let grade = |direction| gaussian_test_grade(3.5, direction, 1.0);
        let both = gaussian_blur_rgba_f32_by_grade(
            &input,
            WIDTH,
            HEIGHT,
            grade(crate::BoxBlurDirection::HorizontalAndVertical),
        );
        let horizontal = gaussian_blur_rgba_f32_by_grade(
            &input,
            WIDTH,
            HEIGHT,
            grade(crate::BoxBlurDirection::Horizontal),
        );
        let vertical = gaussian_blur_rgba_f32_by_grade(
            &input,
            WIDTH,
            HEIGHT,
            grade(crate::BoxBlurDirection::Vertical),
        );

        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let index = y * WIDTH + x;
                if y != HEIGHT / 2 {
                    assert_eq!(horizontal[index][3], 0.0);
                } else if x != WIDTH / 2 {
                    assert!(horizontal[index][3] > 0.0);
                }
                if x != WIDTH / 2 {
                    assert_eq!(vertical[index][3], 0.0);
                } else if y != HEIGHT / 2 {
                    assert!(vertical[index][3] > 0.0);
                }
                if x != WIDTH / 2 && y != HEIGHT / 2 {
                    assert!(both[index][3] > 0.0);
                }
            }
        }
        assert_ne!(both, horizontal);
        assert_ne!(both, vertical);
        assert_ne!(horizontal, vertical);
        assert_eq!(both, gaussian_blur_rgba_f32(&input, WIDTH, HEIGHT, 3.5));
    }

    #[test]
    fn gaussian_controlled_repeat_edge_pixels_is_continuous_across_the_border() {
        const SIZE: usize = 9;
        let constant = [[0.25_f32, 0.5, 0.75, 1.0]; SIZE * SIZE];
        let center = SIZE / 2 * SIZE + SIZE / 2;
        let output = |repeat| {
            gaussian_blur_rgba_f32_by_grade(
                &constant,
                SIZE,
                SIZE,
                gaussian_test_grade(3.0, crate::BoxBlurDirection::HorizontalAndVertical, repeat),
            )
        };
        let zero = output(0.0);
        let quarter = output(0.25);
        let half = output(0.5);
        let three_quarters = output(0.75);
        let one = output(1.0);
        let border_alpha =
            [&zero, &quarter, &half, &three_quarters, &one].map(|pixels| pixels[0][3]);
        for pair in border_alpha.windows(2) {
            assert!(pair[0] < pair[1], "repeat weight must change continuously");
        }
        assert!(border_alpha[0] > 0.0);
        assert!((border_alpha[4] - 1.0).abs() <= 1.0e-6);
        let just_below_half = output(0.49);
        let just_above_half = output(0.51);
        assert!(just_below_half[0][3] < just_above_half[0][3]);
        assert!(just_above_half[0][3] - just_below_half[0][3] < 0.02);
        for pixels in [&zero, &quarter, &half, &three_quarters, &one] {
            for channel in 0..4 {
                assert!((pixels[center][channel] - constant[center][channel]).abs() <= 1.0e-6);
            }
        }
    }

    #[test]
    fn gaussian_controlled_huge_radius_preserves_constant_fields_in_every_direction() {
        let input = vec![[1.75_f32, 0.25, -0.5, 0.4]; 5 * 5];
        for direction in [
            crate::BoxBlurDirection::HorizontalAndVertical,
            crate::BoxBlurDirection::Horizontal,
            crate::BoxBlurDirection::Vertical,
        ] {
            for repeat_edge_pixels in [0.0, 0.5, 1.0] {
                let output = gaussian_blur_rgba_f32_by_grade(
                    &input,
                    5,
                    5,
                    gaussian_test_grade(30_000.0, direction, repeat_edge_pixels),
                );
                for pixel in &output {
                    assert!(pixel.iter().all(|channel| channel.is_finite()));
                }
                if repeat_edge_pixels == 1.0 {
                    for pixel in output {
                        for (actual, expected) in pixel.into_iter().zip([1.75, 0.25, -0.5, 0.4]) {
                            assert!((actual - expected).abs() <= 2.0e-4);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn gaussian_controlled_legacy_defaults_match_legacy_outputs_bitwise() {
        let float_input = (0..7 * 5)
            .map(|index| {
                let value = index as f32 / 35.0;
                [value, 1.0 - value, value * 0.5, 0.25 + value * 0.75]
            })
            .collect::<Vec<_>>();
        let legacy_float = gaussian_blur_rgba_f32(&float_input, 7, 5, 3.5);
        let controlled_float = gaussian_blur_rgba_f32_by_grade(
            &float_input,
            7,
            5,
            gaussian_test_grade(3.5, crate::BoxBlurDirection::HorizontalAndVertical, 1.0),
        );
        assert_eq!(legacy_float.len(), controlled_float.len());
        for (legacy, controlled) in legacy_float.iter().zip(&controlled_float) {
            for channel in 0..4 {
                assert_eq!(legacy[channel].to_bits(), controlled[channel].to_bits());
            }
        }

        let byte_input =
            (0..9 * 6 * 4).map(|index| ((index * 53 + 17) % 251) as u8).collect::<Vec<_>>();
        assert_eq!(
            gaussian_blur_rgba8(&byte_input, 9, 6, 2.25),
            gaussian_blur_rgba8_controlled(
                &byte_input,
                9,
                6,
                gaussian_test_grade(2.25, crate::BoxBlurDirection::HorizontalAndVertical, 1.0,),
            )
        );
    }

    #[test]
    fn gaussian_controlled_rgba8_executes_direction_and_repeat_edge_weight() {
        const WIDTH: usize = 9;
        const HEIGHT: usize = 9;
        const CENTER: usize = HEIGHT / 2 * WIDTH + WIDTH / 2;
        let mut impulse = vec![0_u8; WIDTH * HEIGHT * 4];
        impulse[CENTER * 4..CENTER * 4 + 4].copy_from_slice(&[220, 100, 40, 255]);
        let run = |mut pixels: Vec<u8>, direction, repeat| {
            apply_render_op(
                &mut pixels,
                WIDTH as u32,
                HEIGHT as u32,
                &EffectRenderOp::GaussianBlurControlled {
                    grade: gaussian_test_grade(2.0, direction, repeat),
                },
                0,
            )
            .expect("valid controlled Gaussian blur");
            pixels
        };
        let horizontal = run(impulse.clone(), crate::BoxBlurDirection::Horizontal, 1.0);
        let vertical = run(impulse.clone(), crate::BoxBlurDirection::Vertical, 1.0);
        let both = run(
            impulse.clone(),
            crate::BoxBlurDirection::HorizontalAndVertical,
            1.0,
        );
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let alpha = |pixels: &[u8]| pixels[(y * WIDTH + x) * 4 + 3];
                if y != HEIGHT / 2 {
                    assert_eq!(alpha(&horizontal), 0);
                }
                if x != WIDTH / 2 {
                    assert_eq!(alpha(&vertical), 0);
                }
            }
        }
        assert!(horizontal[(HEIGHT / 2 * WIDTH + WIDTH / 2 - 1) * 4 + 3] > 0);
        assert!(vertical[((HEIGHT / 2 - 1) * WIDTH + WIDTH / 2) * 4 + 3] > 0);
        assert!(both[((HEIGHT / 2 - 1) * WIDTH + WIDTH / 2 - 1) * 4 + 3] > 0);
        assert_ne!(horizontal, vertical);
        assert_ne!(both, horizontal);
        assert_ne!(both, vertical);

        let field = [200_u8, 100, 50, 255].repeat(WIDTH * HEIGHT);
        let opaque = run(
            field.clone(),
            crate::BoxBlurDirection::HorizontalAndVertical,
            1.0,
        );
        let transparent_edges = run(
            field.clone(),
            crate::BoxBlurDirection::HorizontalAndVertical,
            0.0,
        );
        assert_eq!(opaque, field);
        assert_eq!(opaque[CENTER * 4 + 3], 255);
        assert_eq!(transparent_edges[CENTER * 4 + 3], 255);
        assert!(transparent_edges[3] < 255);
        assert_ne!(opaque, transparent_edges);
    }

    #[test]
    fn gaussian_controlled_handles_empty_and_mismatched_buffers() {
        let grade = gaussian_test_grade(2.0, crate::BoxBlurDirection::HorizontalAndVertical, 1.0);
        assert!(gaussian_blur_rgba_f32_by_grade(&[], 0, 0, grade).is_empty());
        assert!(gaussian_blur_rgba8_controlled(&[], 0, 0, grade).is_empty());
        let mismatch = vec![[0.25_f32; 4]; 3];
        assert_eq!(
            gaussian_blur_rgba_f32_by_grade(&mismatch, 2, 2, grade),
            mismatch
        );
        let mismatched_bytes = vec![1_u8, 2, 3, 4, 5];
        assert_eq!(
            gaussian_blur_rgba8_controlled(&mismatched_bytes, 2, 2, grade),
            mismatched_bytes
        );
    }

    #[test]
    fn custom_render_processor_can_modify_effect_render_plan_output() {
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |buffer, _width, _height, params, _frame_seed| {
                let amount = params["amount"].as_f64().unwrap_or(0.0) as f32;
                for px in buffer.chunks_exact_mut(4) {
                    px[0] = unit_to_u8((px[0] as f32 / 255.0 + amount).clamp(0.0, 1.0));
                }
                Ok(())
            },
        ));

        let input = vec![0u8, 0, 0, 255];
        let output = apply_effect_render_plan(
            &input,
            1,
            1,
            &EffectRenderPlan {
                ops: vec![EffectRenderOp::Custom {
                    key: "plugin.render.glow".to_string(),
                    params: serde_json::json!({ "amount": 0.5 }),
                    cache_key: None,
                    cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                    processor: Some(processor),
                }],
            },
            0,
        )
        .expect("execute effect render plan");

        assert_eq!(output[0], 128);
        assert_eq!(output[3], 255);
    }

    #[test]
    fn blend_graph_node_combines_two_inputs() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::UnaryEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::ColorAdjust {
                            exposure: 0.0,
                            contrast: 1.0,
                            saturation: 0.0,
                            working_color_space: WorkingColorSpace::LinearRec709,
                        },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Blend {
                        base: EffectGraphNodeId(0),
                        overlay: EffectGraphNodeId(1),
                        blend_mode: BlendMode::Normal,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };
        let schedule = crate::graph::schedule_effect_render_graph(&graph).expect("schedule graph");
        let input = vec![200u8, 40, 20, 255];

        let output = apply_effect_render_graph(&input, 1, 1, &graph, &schedule, 0)
            .expect("execute effect graph");
        assert_eq!(output[3], 255);
        assert!(output[0] < input[0]);
        assert!(output[1] > input[1]);
    }

    #[test]
    fn mask_graph_node_modulates_alpha() {
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |buffer, _width, _height, _params, _frame_seed| {
                for px in buffer.chunks_exact_mut(4) {
                    px[3] = 64;
                }
                Ok(())
            },
        ));
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::DomainEffect {
                        input: EffectGraphNodeId(0),
                        op: EffectRenderOp::Custom {
                            key: "plugin.render.alpha_mask".to_string(),
                            params: serde_json::json!({}),
                            cache_key: None,
                            cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                            processor: Some(processor),
                        },
                        domain_contract: crate::EffectColorDomainContract {
                            input: crate::EffectColorDomain::SceneLinearRgb,
                            output: crate::EffectColorDomain::AlphaMask,
                        },
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(0),
                        mask: EffectGraphNodeId(1),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };

        let schedule = crate::graph::schedule_effect_render_graph(&graph).expect("schedule graph");
        let input = vec![20u8, 30, 40, 255];
        let output = apply_effect_render_graph(&input, 1, 1, &graph, &schedule, 0)
            .expect("execute alpha-mask effect graph");
        assert_eq!(&output[0..3], &input[0..3]);
        assert_eq!(output[3], 64);
    }

    #[test]
    fn mask_source_and_mask_pipeline_applies_alpha() {
        // Build: Source(0) → MaskSource(1, full-rect, opaque) → Mask(2, input=0, mask=1)
        // Result: output alpha should be modulated by mask (all opaque → no change from mask)
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: 1.0,
                            height: 1.0,
                            corner_radius: 0.0,
                        },
                        feather: 0.0,
                        expansion: 0.0,
                        opacity: 0.5,
                        invert: false,
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(0),
                        mask: EffectGraphNodeId(1),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };

        let schedule = crate::graph::schedule_effect_render_graph(&graph).expect("schedule graph");
        let input = vec![100u8, 150, 200, 200];
        let output = apply_effect_render_graph(&input, 1, 1, &graph, &schedule, 0)
            .expect("execute mask graph");
        // RGB unchanged, alpha halved (200 * 0.5 = 100)
        assert_eq!(&output[0..3], &input[0..3]);
        assert!(
            (output[3] as i32 - 100).abs() <= 1,
            "expected alpha ~100, got {}",
            output[3]
        );
    }

    #[test]
    fn mask_source_half_rect_produces_partial_mask() {
        // Rectangle covering left half of canvas at 50% opacity.
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::MaskSource {
                        shape: crate::mask::MaskShape::Rectangle {
                            x: 0.0,
                            y: 0.0,
                            width: 0.5,
                            height: 1.0,
                            corner_radius: 0.0,
                        },
                        feather: 0.0,
                        expansion: 0.0,
                        opacity: 1.0,
                        invert: false,
                    },
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(2),
                    kind: EffectGraphNodeKind::Mask {
                        input: EffectGraphNodeId(0),
                        mask: EffectGraphNodeId(1),
                        invert: false,
                        mask_op: crate::mask::MaskOp::Add,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(2)),
        };

        let schedule = crate::graph::schedule_effect_render_graph(&graph).expect("schedule graph");
        // 2x1 image: left pixel inside rect, right pixel outside.
        let input = vec![255u8, 255, 255, 255, 255, 255, 255, 255];
        let output = apply_effect_render_graph(&input, 2, 1, &graph, &schedule, 0)
            .expect("execute partial mask graph");
        // Left pixel: alpha modulated (inside mask → opaque → alpha = 255)
        assert_eq!(output[3], 255, "left pixel should stay opaque");
        // Right pixel: alpha = 0 (outside mask, feather=0)
        assert_eq!(output[7], 0, "right pixel should be transparent");
    }

    #[test]
    fn blend_graph_node_supports_shared_input_branch() {
        let graph = EffectRenderGraph {
            nodes: vec![
                EffectGraphNode {
                    id: EffectGraphNodeId(0),
                    kind: EffectGraphNodeKind::Source,
                },
                EffectGraphNode {
                    id: EffectGraphNodeId(1),
                    kind: EffectGraphNodeKind::Blend {
                        base: EffectGraphNodeId(0),
                        overlay: EffectGraphNodeId(0),
                        blend_mode: BlendMode::Screen,
                        opacity: 0.5,
                    },
                },
            ],
            output: Some(EffectGraphNodeId(1)),
        };

        let schedule = crate::graph::schedule_effect_render_graph(&graph).expect("schedule graph");
        let input = vec![64u8, 96, 128, 255];
        let output = apply_effect_render_graph(&input, 1, 1, &graph, &schedule, 0)
            .expect("execute blend graph");
        assert_eq!(output[3], 255);
        assert!(output[0] >= input[0]);
        assert!(output[1] >= input[1]);
        assert!(output[2] >= input[2]);
    }

    #[test]
    fn deterministic_custom_effect_output_hits_shared_cache() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_processor = Arc::clone(&calls);
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            move |buffer, _width, _height, _params, _frame_seed| {
                calls_for_processor.fetch_add(1, Ordering::SeqCst);
                for px in buffer.chunks_exact_mut(4) {
                    px[0] = px[0].saturating_add(10);
                }
                Ok(())
            },
        ));

        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::GaussianBlur { radius: 2.0 },
                EffectRenderOp::Custom {
                    key: "plugin.render.cache_counter".to_string(),
                    params: serde_json::json!({}),
                    cache_key: Some("cache-counter".to_string()),
                    cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                    processor: Some(processor),
                },
            ],
        })
        .expect("compile effect graph");

        let input = vec![12u8, 24, 36, 255];
        let mut session = crate::EffectExecutionSession::default();
        let first = session
            .apply_compiled_rgba8(&input, 1, 1, compiled.as_ref(), 0)
            .expect("execute first cached graph");
        let second = session
            .apply_compiled_rgba8(&input, 1, 1, compiled.as_ref(), 0)
            .expect("execute second cached graph");

        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn frame_dependent_effect_output_cache_respects_frame_seed() {
        let compiled = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::GaussianBlur { radius: 2.0 },
                EffectRenderOp::Grain { amount: 0.5 },
            ],
        })
        .expect("compile grain graph");

        let input = vec![80u8, 90, 100, 255];
        let first = apply_compiled_effect_graph(&input, 1, 1, compiled.as_ref(), 1)
            .expect("execute first seeded graph");
        let second = apply_compiled_effect_graph(&input, 1, 1, compiled.as_ref(), 2)
            .expect("execute second seeded graph");

        assert_ne!(first, second);
    }

    #[test]
    fn deterministic_node_cache_does_not_cross_compiled_graph_identity() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_processor = Arc::clone(&calls);
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            move |buffer, _width, _height, _params, _frame_seed| {
                calls_for_processor.fetch_add(1, Ordering::SeqCst);
                for px in buffer.chunks_exact_mut(4) {
                    px[0] = px[0].saturating_add(20);
                }
                Ok(())
            },
        ));

        let first_graph = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::Custom {
                    key: "plugin.render.shared_subtree".to_string(),
                    params: serde_json::json!({}),
                    cache_key: Some("shared-subtree".to_string()),
                    cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                    processor: Some(processor.clone()),
                },
                EffectRenderOp::ColorAdjust {
                    exposure: 0.0,
                    contrast: 1.0,
                    saturation: 0.0,
                    working_color_space: WorkingColorSpace::LinearRec709,
                },
            ],
        })
        .expect("compile first graph");

        let second_graph = compile_reference_effect_graph(&EffectRenderPlan {
            ops: vec![
                EffectRenderOp::Custom {
                    key: "plugin.render.shared_subtree".to_string(),
                    params: serde_json::json!({}),
                    cache_key: Some("shared-subtree".to_string()),
                    cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                    processor: Some(processor),
                },
                EffectRenderOp::Sharpen { amount: 0.25 },
            ],
        })
        .expect("compile second graph");

        let input = vec![30u8, 60, 90, 255];
        let mut session = crate::EffectExecutionSession::default();
        session
            .apply_compiled_rgba8(&input, 1, 1, first_graph.as_ref(), 0)
            .expect("execute first shared-subtree graph");
        session
            .apply_compiled_rgba8(&input, 1, 1, second_graph.as_ref(), 0)
            .expect("execute second shared-subtree graph");

        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "diagnostic subtree signatures cannot authorize cross-graph pixel reuse"
        );
    }

    #[test]
    fn failing_custom_processor_does_not_commit_partial_frame_changes() {
        let key = "plugin.render.fail_safe";
        let processor = crate::CustomEffectProcessorBinding::new(Arc::new(
            |buffer, _width, _height, _params, _frame_seed| {
                for px in buffer.chunks_exact_mut(4) {
                    px[0] = 255;
                }
                Err(mondrian_core::MondrianError::WorkflowStepFailed {
                    step_id: "plugin.render.fail_safe".to_string(),
                    reason: "intentional failure".to_string(),
                })
            },
        ));

        let input = vec![32u8, 48, 64, 255];
        let error = apply_effect_render_plan(
            &input,
            1,
            1,
            &EffectRenderPlan {
                ops: vec![EffectRenderOp::Custom {
                    key: key.to_string(),
                    params: serde_json::json!({}),
                    cache_key: None,
                    cache_policy: crate::effect::EffectCachePolicy::Deterministic,
                    processor: Some(processor),
                }],
            },
            0,
        )
        .expect_err("failed custom effect must fail closed");

        assert!(matches!(
            error,
            crate::EffectExecutionError::CustomProcessorFailed { ref key, .. }
                if key == "plugin.render.fail_safe"
        ));
    }

    #[test]
    fn failure_from_old_compiled_custom_binding_does_not_quarantine_replacement_definition() {
        let key = "plugin.render.generation_isolation";
        let effect_type = crate::EffectType::External(key.to_owned());
        let contract = crate::EffectExecutionContract {
            execution_modes: crate::EffectExecutionModes::CPU_U8,
            determinism: crate::EffectDeterminism::Deterministic,
            state_model: crate::EffectStateModel::Stateless,
            temporal_input: crate::EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            resource_lifetime: crate::EffectResourceLifetime::Frame,
            topology: crate::EffectGraphTopology::LinearChain,
        };
        let extension_contract = crate::EffectExtensionContract::new("1.0.0")
            .with_runtime_failure_policy(
                crate::EffectExtensionRuntimeFailurePolicy::DisableDefinition,
            );
        crate::register_effect_definition(
            crate::EffectDefinition::new(
                key,
                "Old failing definition",
                Default::default(),
                crate::EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(contract)
            .with_custom_render_backend(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                crate::EffectCachePolicy::Deterministic,
                Arc::new(|_, _, _, _, _| {
                    Err(mondrian_core::MondrianError::WorkflowStepFailed {
                        step_id: "old_custom_generation".to_owned(),
                        reason: "intentional old-generation failure".to_owned(),
                    })
                }),
            )
            .with_extension_contract(extension_contract.clone()),
        )
        .expect("register old definition");
        let old_graph = crate::PreparedEffectProgram::prepare(
            &[crate::EffectNode::new(effect_type.clone())],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare old definition")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("compile old definition");

        crate::register_effect_definition(
            crate::EffectDefinition::new(
                key,
                "Replacement definition",
                Default::default(),
                crate::EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(contract)
            .with_custom_render_backend(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                crate::EffectCachePolicy::Deterministic,
                Arc::new(|buffer, _, _, _, _| {
                    buffer[0] = 91;
                    Ok(())
                }),
            )
            .with_extension_contract(extension_contract),
        )
        .expect("register replacement definition");
        let current_before =
            crate::effect_extension_runtime_status(key).expect("replacement runtime status");
        assert!(!current_before.disabled);

        let error = apply_compiled_effect_graph(&[0, 0, 0, 255], 1, 1, old_graph.as_ref(), 0)
            .expect_err("old processor must report its own failure");
        assert!(matches!(
            error,
            crate::EffectExecutionError::CustomProcessorFailed { .. }
        ));
        let current_after =
            crate::effect_extension_runtime_status(key).expect("replacement runtime status");
        assert_eq!(
            current_after, current_before,
            "old Program failure must not mutate replacement Definition quarantine"
        );

        let replacement_graph = crate::PreparedEffectProgram::prepare(
            &[crate::EffectNode::new(effect_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare replacement definition")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("compile replacement definition");
        let output =
            apply_compiled_effect_graph(&[0, 0, 0, 255], 1, 1, replacement_graph.as_ref(), 0)
                .expect("execute replacement definition");
        assert_eq!(output[0], 91);
    }

    #[test]
    fn lut_render_op_preserves_alpha_and_changes_rgb() {
        let lut = crate::Lut3D {
            name: "red-to-blue".to_string(),
            size: 2,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            data: vec![
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0],
                [0.0, 1.0, 1.0],
                [1.0, 0.0, 0.0],
                [1.0, 0.0, 1.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 1.0],
            ],
        };
        let output = apply_effect_render_plan(
            &[255, 0, 0, 91],
            1,
            1,
            &EffectRenderPlan {
                ops: vec![EffectRenderOp::Lut3D {
                    lut: Arc::new(crate::PreparedLut3D::new(lut)),
                    intensity: 1.0,
                    options: Default::default(),
                }],
            },
            0,
        )
        .expect("execute LUT effect");
        assert_eq!(&output, &[0, 0, 255, 91]);
    }

    #[test]
    fn crop_rgba8_keeps_only_pixel_centers_inside_source_relative_bounds() {
        let mut pixels =
            (0_u8..16).flat_map(|value| [value, value, value, 255]).collect::<Vec<_>>();

        apply_render_op(
            &mut pixels,
            4,
            4,
            &EffectRenderOp::Crop { left: 0.25, top: 0.25, right: 0.25, bottom: 0.25 },
            0,
        )
        .expect("execute RGBA8 Crop");

        for (index, pixel) in pixels.chunks_exact(4).enumerate() {
            let x = index % 4;
            let y = index / 4;
            if (1..3).contains(&x) && (1..3).contains(&y) {
                assert_eq!(pixel, &[index as u8, index as u8, index as u8, 255]);
            } else {
                assert_eq!(pixel, &[0, 0, 0, 0]);
            }
        }
    }

    #[test]
    fn crop_partial_region_uses_complete_frame_coordinates() {
        let source = [
            [0.2, 0.3, 0.4, 1.0],
            [0.5, 0.6, 0.7, 1.0],
            [0.8, 0.9, 1.0, 1.0],
            [1.1, 1.2, 1.3, 1.0],
        ];
        let mut region_pixels = source.to_vec();
        let supported = apply_render_op_f32_region_controlled(
            &mut region_pixels,
            EffectRasterRegion::new(4, 4, 2, 1, 2, 2),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &EffectRenderOp::Crop { left: 0.25, top: 0.25, right: 0.25, bottom: 0.25 },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("execute partial-region Crop");

        assert!(supported);
        assert_eq!(
            region_pixels,
            vec![source[0], [0.0; 4], source[2], [0.0; 4]]
        );
    }

    #[test]
    fn crop_rejects_non_finite_insets() {
        let error = apply_render_op(
            &mut vec![255, 255, 255, 255],
            1,
            1,
            &EffectRenderOp::Crop { left: f32::NAN, top: 0.0, right: 0.0, bottom: 0.0 },
            0,
        )
        .expect_err("non-finite Crop must fail closed");

        assert!(matches!(
            error,
            EffectExecutionError::InvalidRenderParameter { op: "crop", parameter: "insets" }
        ));
    }

    #[test]
    fn crop_controlled_rgba8_is_rejected_and_requires_float32() {
        let grade =
            crate::CropGrade::new(0.25, 0.25, 0.25, 0.25, true, 5.0).expect("valid CropGrade");
        let error = apply_render_op(
            &mut vec![255, 255, 255, 255],
            1,
            1,
            &EffectRenderOp::CropControlled { grade },
            0,
        )
        .expect_err("RGBA8 must not execute controlled Crop");

        assert!(matches!(
            error,
            EffectExecutionError::InvalidRenderParameter {
                op: "crop_controlled",
                parameter: "requires_float32",
            }
        ));
    }

    #[test]
    fn exposure_grade_rgba8_is_rejected_and_requires_float32() {
        let neutral = crate::ExposureStage::new(0.0, 0.0, 1.0).expect("neutral exposure stage");
        let grade = crate::ExposureGrade::new(
            crate::ExposureChannels::Master,
            crate::ExposureStage::new(1.0, 0.0, 1.0).expect("exposed master stage"),
            neutral,
            neutral,
            neutral,
            false,
        )
        .expect("valid exposure grade");
        let error = apply_render_op(
            &mut vec![255, 255, 255, 255],
            1,
            1,
            &EffectRenderOp::ExposureGrade { grade },
            0,
        )
        .expect_err("RGBA8 must not execute the Float32 exposure grade");

        assert!(matches!(
            error,
            EffectExecutionError::InvalidRenderParameter {
                op: "exposure_grade",
                parameter: "requires_float32",
            }
        ));
    }

    #[test]
    fn crop_controlled_zoom_refuses_partial_regions_without_writing() {
        let grade =
            crate::CropGrade::new(0.25, 0.25, 0.25, 0.25, true, 5.0).expect("valid CropGrade");
        let source = vec![[0.2, 0.4, 0.6, 1.0]; 4];
        let mut region_pixels = source.clone();

        let supported = apply_render_op_f32_region_controlled(
            &mut region_pixels,
            EffectRasterRegion::new(4, 4, 1, 1, 2, 2),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &EffectRenderOp::CropControlled { grade },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("refuse partial-region zoom Crop");

        assert!(!supported);
        assert_eq!(region_pixels, source);
    }

    #[test]
    fn crop_controlled_partial_feather_uses_complete_frame_edges() {
        let grade = crate::CropGrade::new(0.0, 0.0, 0.0, 0.0, false, 3.0).expect("valid CropGrade");
        let op = EffectRenderOp::CropControlled { grade };
        let source = (0..16)
            .map(|index| {
                let x = (index % 4) as f32;
                let y = (index / 4) as f32;
                [0.1 + x * 0.05, 0.2 + y * 0.04, 0.3, 0.5]
            })
            .collect::<Vec<_>>();
        let mut whole_frame = source.clone();
        assert!(apply_render_op_f32_region_controlled(
            &mut whole_frame,
            EffectRasterRegion::new(4, 4, 0, 0, 4, 4),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &op,
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("whole-frame feathered Crop"));
        let mut region = source[5..7].to_vec();
        region.extend_from_slice(&source[9..11]);
        let supported = apply_render_op_f32_region_controlled(
            &mut region,
            EffectRasterRegion::new(4, 4, 1, 1, 2, 2),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &op,
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("partial-region feathered Crop");

        assert!(supported);
        for (index, pixel) in region.iter().enumerate() {
            let source_index = 5 + (index / 2) * 4 + (index % 2);
            assert_eq!(pixel[..3], source[source_index][..3]);
            assert_eq!(*pixel, whole_frame[source_index]);
            assert!((pixel[3] - 0.25).abs() <= 1.0e-6);
        }
    }

    #[test]
    fn crop_controlled_checkpoints_cover_dispatch_entry_and_each_output_row() {
        let grade = crate::CropGrade::new(0.0, 0.0, 0.0, 0.0, true, 2.0).expect("valid CropGrade");
        let mut pixels = vec![[0.3, 0.5, 0.7, 1.0]; 12];
        let mut checkpoints = 0;
        let mut checkpoint = || {
            checkpoints += 1;
            Ok::<(), Infallible>(())
        };

        let supported = apply_render_op_f32_region_controlled(
            &mut pixels,
            EffectRasterRegion::new(4, 3, 0, 0, 4, 3),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &EffectRenderOp::CropControlled { grade },
            0,
            &mut checkpoint,
        )
        .expect("checkpointed Crop");

        assert!(supported);
        // One dispatcher entry check, one kernel planning check, then one
        // cooperative check per output row.
        assert_eq!(checkpoints, 1 + 1 + 3);
    }

    #[test]
    fn crop_controlled_zero_controls_match_legacy_f32_crop() {
        fn apply(pixels: &mut Vec<[f32; 4]>, op: &EffectRenderOp) -> bool {
            apply_render_op_f32_region_controlled(
                pixels,
                EffectRasterRegion::new(4, 4, 0, 0, 4, 4),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                op,
                0,
                &mut || Ok::<(), Infallible>(()),
            )
            .expect("execute f32 Crop")
        }

        let legacy = EffectRenderOp::Crop { left: 0.25, top: 0.25, right: 0.25, bottom: 0.25 };
        let grade =
            crate::CropGrade::new(0.25, 0.25, 0.25, 0.25, false, 0.0).expect("valid CropGrade");
        let controlled = EffectRenderOp::CropControlled { grade };
        let source = (0..16)
            .map(|index| {
                let x = (index % 4) as f32;
                let y = (index / 4) as f32;
                [0.05 + x * 0.07, 0.11 + y * 0.09, 0.2 + (x + y) * 0.05, 1.0]
            })
            .collect::<Vec<_>>();
        let mut legacy_pixels = source.clone();
        let mut controlled_pixels = source;

        assert!(apply(&mut legacy_pixels, &legacy));
        assert!(apply(&mut controlled_pixels, &controlled));

        assert_eq!(legacy_pixels, controlled_pixels);
        assert_eq!(
            legacy_pixels.iter().filter(|pixel| pixel[3] == 1.0).count(),
            4
        );
    }
}

#[cfg(test)]
mod panic_payload_contract_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    #[derive(Debug, Default)]
    struct Counts {
        calls: AtomicUsize,
        prepares: AtomicUsize,
        instance_drops: AtomicUsize,
        payload_drops: AtomicUsize,
        panic_enabled: AtomicBool,
        panic_entered: AtomicBool,
    }

    #[derive(Debug)]
    struct OpaquePanicPayload(Arc<Counts>);

    impl Drop for OpaquePanicPayload {
        fn drop(&mut self) {
            self.0.payload_drops.fetch_add(1, Ordering::SeqCst);
            panic!("opaque plugin panic payload destructor executed");
        }
    }

    fn contract(modes: crate::EffectExecutionModes) -> crate::EffectExecutionContract {
        crate::EffectExecutionContract {
            execution_modes: modes,
            determinism: crate::EffectDeterminism::Nondeterministic,
            roi_propagation: crate::EffectRoiPropagation::UnknownRequiresFullFrame,
            ..crate::EffectExecutionContract::IDENTITY
        }
    }

    fn definition(key: &str, modes: crate::EffectExecutionModes) -> crate::EffectDefinition {
        crate::EffectDefinition::new(
            key,
            "Panic isolation probe",
            Default::default(),
            crate::EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(contract(modes))
        .with_extension_contract(
            crate::EffectExtensionContract::new("1.0.0").with_runtime_failure_policy(
                crate::EffectExtensionRuntimeFailurePolicy::DisableDefinition,
            ),
        )
    }

    fn compiled_operation(definition: crate::EffectDefinition, key: &str) -> EffectRenderOp {
        crate::register_effect_definition(definition).expect("register actual provider");
        let graph = crate::PreparedEffectProgram::prepare(
            &[crate::EffectNode::new(crate::EffectType::External(
                key.to_owned(),
            ))],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare actual provider")
        .evaluate(mondrian_core::TimelineTime::ZERO)
        .expect("compile actual provider");
        graph
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                crate::EffectGraphNodeKind::UnaryEffect { op, .. }
                | crate::EffectGraphNodeKind::DomainEffect { op, .. }
                    if matches!(op, EffectRenderOp::Custom { .. }) =>
                {
                    Some(op.clone())
                }
                _ => None,
            })
            .expect("compiler-bound custom operation")
    }

    fn float_frame() -> crate::EffectFloatFrame {
        crate::EffectFloatFrame::from_pixels(
            crate::EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightCoverage,
            ),
            mondrian_core::ImageSampling::UNIT_SQUARE,
            vec![[2.0, -0.25, 0.5, 1.0]],
        )
        .expect("finite HDR coverage frame")
    }

    fn assert_fault(error: EffectExecutionError, key: &str, counts: &Counts) {
        assert!(matches!(
            error,
            EffectExecutionError::CustomProcessorFailed { key: failed_key, reason }
                if failed_key == key && reason == "custom render processor panicked"
        ));
        assert_eq!(counts.payload_drops.load(Ordering::SeqCst), 0);
        let status = crate::effect_extension_runtime_status(key).expect("actual provider status");
        assert!(
            status.disabled,
            "actual provider fault must enter its quarantine"
        );
    }

    #[test]
    fn panic_payload_u8_callback_keeps_original_frame_and_quarantines() {
        let key = format!("test.panic-payload.u8.{}", mondrian_core::EffectId::new());
        let counts = Arc::new(Counts::default());
        let callback_counts = Arc::clone(&counts);
        let op = compiled_operation(
            definition(&key, crate::EffectExecutionModes::CPU_U8).with_custom_render_backend(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                None,
                crate::EffectCachePolicy::Uncacheable,
                Arc::new(move |staged, _, _, _, _| {
                    callback_counts.calls.fetch_add(1, Ordering::SeqCst);
                    staged[0] = 231;
                    std::panic::panic_any(OpaquePanicPayload(Arc::clone(&callback_counts)));
                }),
            ),
            &key,
        );
        let original = vec![32u8, 48, 64, 255];
        let mut frame = original.clone();
        let outer = catch_unwind(AssertUnwindSafe(|| {
            apply_render_op(&mut frame, 1, 1, &op, 0)
        }));
        let error = outer
            .expect("opaque destructor must not escape processor isolation")
            .expect_err("processor panic is a structured fault");
        assert_fault(error, &key, &counts);
        assert_eq!(frame, original, "staged mutation must never publish");
        assert_eq!(counts.calls.load(Ordering::SeqCst), 1, "no DSP replay");
    }

    #[test]
    fn panic_payload_float_callback_keeps_original_frame_and_quarantines() {
        let key = format!(
            "test.panic-payload.float.{}",
            mondrian_core::EffectId::new()
        );
        let counts = Arc::new(Counts::default());
        let callback_counts = Arc::clone(&counts);
        let op = compiled_operation(
            definition(&key, crate::EffectExecutionModes::CPU_F32)
                .with_custom_float_render_backend(
                    Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                    None,
                    crate::EffectCachePolicy::Uncacheable,
                    Arc::new(move |staged, _, _| {
                        callback_counts.calls.fetch_add(1, Ordering::SeqCst);
                        staged.pixels_mut()[0][0] = -99.0;
                        std::panic::panic_any(OpaquePanicPayload(Arc::clone(&callback_counts)));
                    }),
                ),
            &key,
        );
        let original = float_frame();
        let mut frame = original.clone();
        let outer = catch_unwind(AssertUnwindSafe(|| {
            apply_custom_render_op_f32(
                &mut frame,
                &op,
                0,
                None,
                16,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
        }));
        let error = outer
            .expect("opaque destructor must not escape processor isolation")
            .expect_err("processor panic is a structured fault");
        assert_fault(error, &key, &counts);
        assert_eq!(frame, original, "staged mutation must never publish");
        assert_eq!(counts.calls.load(Ordering::SeqCst), 1, "no DSP replay");
    }

    #[derive(Debug)]
    struct PanicFactory(Arc<Counts>);

    #[derive(Debug)]
    struct PanicInstance(Arc<Counts>);

    impl Drop for PanicInstance {
        fn drop(&mut self) {
            self.0.instance_drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl crate::EffectFloatProcessorFactory for PanicFactory {
        fn alpha_contract(&self) -> crate::EffectAlphaContract {
            crate::EffectAlphaContract::COVERAGE_OPERATION
        }

        fn feedback_budget_bytes(&self) -> usize {
            0
        }

        fn storage(
            &self,
            _: crate::EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<crate::EffectFloatProcessorStorage> {
            crate::EffectFloatProcessorStorage::new(16, 16)
        }

        fn prepare(
            &self,
            _: crate::EffectFloatProcessorPreparation,
            _: &mut crate::EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn crate::EffectFloatProcessorInstance>> {
            self.0.prepares.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(PanicInstance(Arc::clone(&self.0))))
        }
    }

    impl crate::EffectFloatProcessorInstance for PanicInstance {
        fn process(
            &mut self,
            staged: &mut crate::EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            _: &mut crate::EffectProcessorControl<'_>,
            _resources: &mut crate::EffectProcessorResources<'_>,
        ) -> Result<Option<crate::EffectProcessorFeedback>, crate::EffectProcessorInvocationError>
        {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            if self.0.panic_enabled.load(Ordering::SeqCst) {
                staged.pixels_mut()[0][0] = -99.0;
                self.0.panic_entered.store(true, Ordering::SeqCst);
                std::panic::panic_any(OpaquePanicPayload(Arc::clone(&self.0)));
            }
            Ok(None)
        }
    }

    #[derive(Debug, Default)]
    struct InputFailureState {
        calls: AtomicUsize,
        prepares: AtomicUsize,
        drops: AtomicUsize,
        failing: AtomicBool,
        entered: AtomicBool,
    }

    #[derive(Debug)]
    struct InputFailureFactory(Arc<InputFailureState>, usize);
    #[derive(Debug)]
    struct InputFailureInstance(Arc<InputFailureState>, usize);

    impl Drop for InputFailureInstance {
        fn drop(&mut self) {
            self.0.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl crate::EffectFloatProcessorFactory for InputFailureFactory {
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn alpha_contract(&self) -> crate::EffectAlphaContract {
            crate::EffectAlphaContract::COVERAGE_OPERATION
        }
        fn storage(
            &self,
            _: crate::EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<crate::EffectFloatProcessorStorage> {
            crate::EffectFloatProcessorStorage::new(16, 16)
        }
        fn prepare(
            &self,
            _: crate::EffectFloatProcessorPreparation,
            _: &mut crate::EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn crate::EffectFloatProcessorInstance>> {
            self.0.prepares.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(InputFailureInstance(Arc::clone(&self.0), self.1)))
        }
    }
    impl crate::EffectFloatProcessorInstance for InputFailureInstance {
        fn process(
            &mut self,
            staged: &mut crate::EffectFloatFrame,
            _: &serde_json::Value,
            _: i64,
            _: &mut crate::EffectProcessorControl<'_>,
            _: &mut crate::EffectProcessorResources<'_>,
        ) -> Result<Option<crate::EffectProcessorFeedback>, crate::EffectProcessorInvocationError>
        {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            if !self.0.failing.load(Ordering::SeqCst) {
                return Ok(None);
            }
            staged.pixels_mut()[0][0] = -99.0;
            self.0.entered.store(true, Ordering::SeqCst);
            let error = match self.1 {
                0 => EffectExecutionError::CustomProcessorFailed {
                    key: "actual.upstream".into(),
                    reason: "upstream native failure".into(),
                },
                1 => EffectExecutionError::CustomProcessorBudgetExceeded {
                    key: "actual.upstream".into(),
                    required_bytes: 512,
                    budget_bytes: 64,
                },
                2 => EffectExecutionError::CustomProcessorUnavailable {
                    key: "actual.upstream".into(),
                },
                _ => EffectExecutionError::InputUnavailable {
                    reason: "upstream delivery refused".into(),
                },
            };
            Err(crate::EffectProcessorInvocationError::InputFailed(
                Box::new(error),
            ))
        }
    }

    #[test]
    fn upstream_failure_retires_waiting_owner_without_quarantine_or_publication() {
        for kind in 0..4 {
            for stop in [
                None,
                Some(crate::EffectProcessorStopReason::Canceled),
                Some(crate::EffectProcessorStopReason::DeadlineExpired),
            ] {
                let key = format!("test.input-failure.{}", mondrian_core::EffectId::new());
                let state = Arc::new(InputFailureState::default());
                let op = compiled_operation(
                    definition(&key, crate::EffectExecutionModes::CPU_F32)
                        .with_custom_float_processor_factory(
                            Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                            None,
                            crate::EffectCachePolicy::Uncacheable,
                            Arc::new(InputFailureFactory(Arc::clone(&state), kind)),
                        ),
                    &key,
                );
                let mut session =
                    crate::EffectExecutionSession::new(crate::EffectExecutionSessionConfig {
                        max_processor_instances: 1,
                        max_processor_bytes: 16,
                        ..crate::EffectExecutionSessionConfig::uncached(1024)
                    });
                let original = float_frame();
                let mut frame = original.clone();
                apply_custom_render_op_f32(
                    &mut frame,
                    &op,
                    0,
                    Some(&mut session),
                    16,
                    &mut crate::EffectProcessorControl::uncancelled(),
                )
                .unwrap();
                assert_eq!(session.diagnostics().processor_instances, 1);
                state.failing.store(true, Ordering::SeqCst);
                let mut checkpoint =
                    || state.entered.load(Ordering::SeqCst).then_some(stop).flatten();
                let error = apply_custom_render_op_f32(
                    &mut frame,
                    &op,
                    1,
                    Some(&mut session),
                    16,
                    &mut crate::EffectProcessorControl::new(&mut checkpoint),
                )
                .unwrap_err();
                if let Some(reason) = stop {
                    assert!(
                        matches!(error, EffectExecutionError::CustomProcessorStopped { reason: actual } if reason == actual)
                    );
                } else {
                    match (kind, error) {
                        (0, EffectExecutionError::CustomProcessorFailed { key, reason }) => {
                            assert_eq!(key, "actual.upstream");
                            assert_eq!(reason, "upstream native failure");
                        }
                        (
                            1,
                            EffectExecutionError::CustomProcessorBudgetExceeded {
                                key,
                                required_bytes: 512,
                                budget_bytes: 64,
                            },
                        ) => assert_eq!(key, "actual.upstream"),
                        (2, EffectExecutionError::CustomProcessorUnavailable { key }) => {
                            assert_eq!(key, "actual.upstream")
                        }
                        (3, EffectExecutionError::InputUnavailable { reason }) => {
                            assert_eq!(reason, "upstream delivery refused")
                        }
                        (_, other) => panic!("lost original input error: {other:?}"),
                    }
                }
                assert_eq!(frame, original, "failed parent staging never publishes");
                assert_eq!(state.calls.load(Ordering::SeqCst), 2, "no replay");
                assert_eq!(
                    state.prepares.load(Ordering::SeqCst),
                    1,
                    "one actual warm owner"
                );
                assert_eq!(state.drops.load(Ordering::SeqCst), 1);
                assert_eq!(session.diagnostics().processor_instances, 0);
                assert!(!crate::effect_extension_runtime_status(&key).unwrap().disabled);
                state.failing.store(false, Ordering::SeqCst);
                apply_custom_render_op_f32(
                    &mut frame,
                    &op,
                    2,
                    Some(&mut session),
                    16,
                    &mut crate::EffectProcessorControl::uncancelled(),
                )
                .unwrap();
                assert_eq!(
                    state.prepares.load(Ordering::SeqCst),
                    2,
                    "a fresh invocation remains available"
                );
                assert_eq!(frame, original);
            }
        }
    }

    fn prime_factory(
        key: &str,
        counts: &Arc<Counts>,
    ) -> (EffectRenderOp, crate::EffectExecutionSession) {
        let op = compiled_operation(
            definition(key, crate::EffectExecutionModes::CPU_F32)
                .with_custom_float_processor_factory(
                    Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                    None,
                    crate::EffectCachePolicy::Uncacheable,
                    Arc::new(PanicFactory(Arc::clone(counts))),
                ),
            key,
        );
        let mut session = crate::EffectExecutionSession::new(crate::EffectExecutionSessionConfig {
            max_processor_instances: 1,
            max_processor_bytes: 16,
            ..crate::EffectExecutionSessionConfig::uncached(1024)
        });
        let original = float_frame();
        let mut frame = original.clone();
        apply_custom_render_op_f32(
            &mut frame,
            &op,
            0,
            Some(&mut session),
            16,
            &mut crate::EffectProcessorControl::uncancelled(),
        )
        .expect("positive control retains the real instance");
        assert_eq!(frame, original);
        assert_eq!(session.diagnostics().processor_instances, 1);
        assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
        counts.panic_enabled.store(true, Ordering::SeqCst);
        (op, session)
    }

    #[test]
    fn panic_payload_float_factory_retires_once_without_publishing_or_replay() {
        let key = format!(
            "test.panic-payload.factory.{}",
            mondrian_core::EffectId::new()
        );
        let counts = Arc::new(Counts::default());
        let (op, mut session) = prime_factory(&key, &counts);
        let original = float_frame();
        let mut frame = original.clone();
        let outer = catch_unwind(AssertUnwindSafe(|| {
            apply_custom_render_op_f32(
                &mut frame,
                &op,
                1,
                Some(&mut session),
                16,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
        }));
        let error = outer
            .expect("opaque destructor must not escape processor isolation")
            .expect_err("processor panic is a structured fault");
        assert_fault(error, &key, &counts);
        assert_eq!(frame, original);
        assert_eq!(
            counts.calls.load(Ordering::SeqCst),
            2,
            "one warm call and one fault"
        );
        assert_eq!(
            counts.prepares.load(Ordering::SeqCst),
            1,
            "same actual instance"
        );
        assert_eq!(
            counts.instance_drops.load(Ordering::SeqCst),
            1,
            "retire exactly once"
        );
        assert_eq!(session.diagnostics().processor_instances, 0);
    }

    #[test]
    fn panic_payload_is_released_before_float_factory_owner_stop_checkpoint() {
        for reason in [
            crate::EffectProcessorStopReason::Canceled,
            crate::EffectProcessorStopReason::DeadlineExpired,
        ] {
            let key = format!("test.panic-payload.stop.{}", mondrian_core::EffectId::new());
            let counts = Arc::new(Counts::default());
            let (op, mut session) = prime_factory(&key, &counts);
            let original = float_frame();
            let mut frame = original.clone();
            let mut checkpoint = || counts.panic_entered.load(Ordering::SeqCst).then_some(reason);
            let outer = catch_unwind(AssertUnwindSafe(|| {
                apply_custom_render_op_f32(
                    &mut frame,
                    &op,
                    1,
                    Some(&mut session),
                    16,
                    &mut crate::EffectProcessorControl::new(&mut checkpoint),
                )
            }));
            let error = outer
                .expect("owner stop must not drop an opaque panic payload")
                .expect_err("the original owner stop remains authoritative");
            assert!(
                matches!(error, EffectExecutionError::CustomProcessorStopped {
                reason: actual,
            } if actual == reason)
            );
            assert_eq!(frame, original);
            assert_eq!(counts.payload_drops.load(Ordering::SeqCst), 0);
            assert_eq!(counts.calls.load(Ordering::SeqCst), 2, "no fault replay");
            assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
            assert_eq!(counts.instance_drops.load(Ordering::SeqCst), 1);
            assert_eq!(session.diagnostics().processor_instances, 0);
            assert!(
                !crate::effect_extension_runtime_status(&key)
                    .expect("actual provider status")
                    .disabled,
                "owner stop is not quarantine"
            );
        }
    }

    #[derive(Debug)]
    struct SizingPanicFactory(Arc<Counts>);

    impl crate::EffectFloatProcessorFactory for SizingPanicFactory {
        fn alpha_contract(&self) -> crate::EffectAlphaContract {
            crate::EffectAlphaContract::COVERAGE_OPERATION
        }

        fn feedback_budget_bytes(&self) -> usize {
            0
        }

        fn storage(
            &self,
            _: crate::EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<crate::EffectFloatProcessorStorage> {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any(OpaquePanicPayload(Arc::clone(&self.0)));
        }

        fn prepare(
            &self,
            _: crate::EffectFloatProcessorPreparation,
            _: &mut crate::EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn crate::EffectFloatProcessorInstance>> {
            self.0.prepares.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(PanicInstance(Arc::clone(&self.0))))
        }
    }

    #[test]
    fn panic_payload_factory_sizing_public_graph_refuses_before_prepare_or_dsp() {
        let key = format!(
            "test.panic-payload.sizing.{}",
            mondrian_core::EffectId::new()
        );
        let counts = Arc::new(Counts::default());
        let op = compiled_operation(
            definition(&key, crate::EffectExecutionModes::CPU_F32)
                .with_custom_float_processor_factory(
                    Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                    None,
                    crate::EffectCachePolicy::Uncacheable,
                    Arc::new(SizingPanicFactory(Arc::clone(&counts))),
                ),
            &key,
        );
        let graph =
            crate::compile_reference_effect_graph(&crate::EffectRenderPlan { ops: vec![op] })
                .expect("existing compiler retains the actual provider binding");
        let original = float_frame();
        let original_pixels = original.pixels().to_vec();
        let mut session =
            crate::EffectExecutionSession::new(crate::EffectExecutionSessionConfig::uncached(1024));
        let outer = catch_unwind(AssertUnwindSafe(|| {
            session.apply_compiled_rgba_f32(
                original.view(),
                &graph,
                0,
                &mut crate::EffectProcessorControl::uncancelled(),
            )
        }));
        let error = outer
            .expect("sizing payload destructor must stay inside isolation")
            .expect_err("sizing panic must be a structured public graph failure");
        assert!(matches!(
            error,
            crate::EffectFloatExecutionError::CustomProcessor(
                EffectExecutionError::CustomProcessorFailed { key: failed_key, reason },
            ) if failed_key == key && reason == "custom processor sizing panicked"
        ));
        assert_eq!(original.pixels(), original_pixels);
        assert_eq!(counts.payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            counts.calls.load(Ordering::SeqCst),
            1,
            "one admission, no replay"
        );
        assert_eq!(
            counts.prepares.load(Ordering::SeqCst),
            0,
            "sizing precedes prepare"
        );
        assert_eq!(
            counts.instance_drops.load(Ordering::SeqCst),
            0,
            "no instance existed"
        );
        assert_eq!(session.diagnostics().processor_instances, 0);
        assert!(
            crate::effect_extension_runtime_status(&key)
                .expect("actual provider status")
                .disabled
        );
    }
}
