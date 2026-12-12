//! Prepare a normalized RGB-to-RGB transform from two authored ICC profiles.

use crate::color_models::IccRenderingIntent;
use moxcms::{
    Chromaticity, ColorProfile, DataColorSpace, Layout, ProfileClass, RenderingIntent,
    ToneCurveEvaluator, ToneReprCurve, TransformOptions, Vector3d,
};
use std::io::Read;
use std::path::Path;
use thiserror::Error;

/// Read an ICC payload with a bounded buffer for both preparation and revalidation.
pub fn read_rgb_profile_file(path: &Path) -> std::io::Result<Vec<u8>> {
    const MAX_PROFILE_BYTES: u64 = 16 * 1024 * 1024;
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    (&mut file).take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ICC profile exceeds 16 MiB",
        ));
    }
    Ok(bytes)
}

/// ICC evaluation policy used when baking a shared CPU and GPU transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IccRgbTransformOptions {
    pub linearize_input: bool,
    pub linearize_output: bool,
    pub intent: IccRenderingIntent,
    pub black_point_compensation: bool,
    pub scene_compensation: IccSceneCompensation,
}

/// Apply scene/display contrast only to ICC profiles with declared image states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IccSceneCompensation {
    #[default]
    Automatic,
    Enabled,
    Disabled,
}

/// A normalized RGB cube with red as the fastest-varying axis.
#[derive(Debug)]
pub struct IccRgbTransformLut {
    pub edge: u32,
    /// The cube is sampled at the square root of each normalized input channel.
    pub sqrt_input: bool,
    pub samples: Vec<[f32; 3]>,
}

#[derive(Debug, Error)]
pub enum IccRgbTransformError {
    #[error("invalid {side} ICC profile: {reason}")]
    Profile { side: &'static str, reason: String },
    #[error("failed to create ICC RGB transform: {0}")]
    Create(String),
    #[error("failed to sample ICC RGB transform: {0}")]
    Sample(String),
    #[error("ICC transform produced a non-finite value at sample {0}")]
    NonFinite(usize),
}

impl IccRgbTransformLut {
    /// Bake a bounded Float32 transform that can be uploaded once per program.
    pub fn from_profiles(
        input: &[u8],
        output: &[u8],
        options: IccRgbTransformOptions,
    ) -> Result<Self, IccRgbTransformError> {
        let scene_input = scene_referred(input);
        let scene_output = scene_referred(output);
        let input = parse_rgb_profile(input, "input", options.linearize_input, true)?;
        let output = parse_rgb_profile(output, "output", options.linearize_output, false)?;
        let scene_exponent = scene_exponent(scene_input, scene_output, options.scene_compensation)?;
        let sqrt_input = !has_directional_lut(&input, true)
            && separate_trcs(&input).is_some_and(|curves| curves.into_iter().all(is_linear_curve));
        const EDGE: u32 = 65;
        let axis_sample = |index| {
            let x = index as f32 / (EDGE - 1) as f32;
            if sqrt_input {
                x * x
            } else {
                x
            }
        };
        let mut source = Vec::with_capacity((EDGE.pow(3) * 3) as usize);
        for blue in 0..EDGE {
            for green in 0..EDGE {
                for red in 0..EDGE {
                    source.extend([red, green, blue].map(axis_sample));
                }
            }
        }
        let mut converted = vec![0.0_f32; source.len()];
        if options.black_point_compensation
            || options.intent == IccRenderingIntent::AbsoluteColorimetric
            || scene_exponent != 1.0
        {
            sample_matrix_with_pcs_adjustment(
                &input,
                &output,
                options,
                scene_exponent,
                &source,
                &mut converted,
            )?;
        } else {
            let transform_options = TransformOptions {
                rendering_intent: match options.intent {
                    IccRenderingIntent::Perceptual => RenderingIntent::Perceptual,
                    IccRenderingIntent::RelativeColorimetric => {
                        RenderingIntent::RelativeColorimetric
                    }
                    IccRenderingIntent::Saturation => RenderingIntent::Saturation,
                    IccRenderingIntent::AbsoluteColorimetric => {
                        RenderingIntent::AbsoluteColorimetric
                    }
                },
                allow_use_cicp_transfer: false,
                prefer_fixed_point: false,
                ..TransformOptions::default()
            };
            let transform = input
                .create_transform_f32(Layout::Rgb, &output, Layout::Rgb, transform_options)
                .map_err(|error| IccRgbTransformError::Create(error.to_string()))?;
            transform
                .transform(&source, &mut converted)
                .map_err(|error| IccRgbTransformError::Sample(error.to_string()))?;
        }
        let samples = converted
            .chunks_exact(3)
            .enumerate()
            .map(|(index, rgb)| {
                if rgb.iter().all(|value| value.is_finite()) {
                    Ok([rgb[0], rgb[1], rgb[2]])
                } else {
                    Err(IccRgbTransformError::NonFinite(index))
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { edge: EDGE, sqrt_input, samples })
    }
}

fn scene_referred(bytes: &[u8]) -> Option<bool> {
    let count = u32::from_be_bytes(bytes.get(128..132)?.try_into().ok()?) as usize;
    let tags_end = count.checked_mul(12)?.checked_add(132)?;
    let tag = bytes.get(132..tags_end)?.chunks_exact(12).find(|tag| &tag[..4] == b"ciis")?;
    let offset = u32::from_be_bytes(tag[4..8].try_into().ok()?) as usize;
    let length = u32::from_be_bytes(tag[8..12].try_into().ok()?) as usize;
    let tag = bytes.get(offset..offset.checked_add(length)?)?;
    if tag.get(..4)? != b"sig " {
        return None;
    }
    match tag.get(8..12)? {
        b"scoe" | b"sape" => Some(true),
        b"rhoc" | b"rpoc" => Some(false),
        _ => None,
    }
}

fn scene_exponent(
    input: Option<bool>,
    output: Option<bool>,
    policy: IccSceneCompensation,
) -> Result<f64, IccRgbTransformError> {
    // Native HDTV system-gamma approximation using linear PCS luminance.
    const SYSTEM_GAMMA: f64 = 2.2 / 1.9;
    match (policy, input, output) {
        (IccSceneCompensation::Disabled, _, _) => Ok(1.0),
        (_, Some(true), Some(false)) => Ok(SYSTEM_GAMMA),
        (_, Some(false), Some(true)) => Ok(1.0 / SYSTEM_GAMMA),
        (_, Some(_), Some(_)) | (IccSceneCompensation::Automatic, _, _) => Ok(1.0),
        (IccSceneCompensation::Enabled, _, _) => Err(IccRgbTransformError::Create(
            "scene compensation requires an ICC image-state tag in both profiles".into(),
        )),
    }
}

fn has_directional_lut(profile: &ColorProfile, is_input: bool) -> bool {
    if is_input {
        profile.lut_a_to_b_perceptual.is_some()
            || profile.lut_a_to_b_colorimetric.is_some()
            || profile.lut_a_to_b_saturation.is_some()
    } else {
        profile.lut_b_to_a_perceptual.is_some()
            || profile.lut_b_to_a_colorimetric.is_some()
            || profile.lut_b_to_a_saturation.is_some()
    }
}

fn separate_trcs(profile: &ColorProfile) -> Option<[&ToneReprCurve; 3]> {
    if profile.pcs != DataColorSpace::Xyz {
        return None;
    }
    Some([
        profile.red_trc.as_ref()?,
        profile.green_trc.as_ref()?,
        profile.blue_trc.as_ref()?,
    ])
}

fn is_linear_curve(curve: &ToneReprCurve) -> bool {
    match curve {
        ToneReprCurve::Lut(table) => match table.as_slice() {
            [] | [256] => true,
            [_] => false,
            _ => table.iter().enumerate().all(|(index, &value)| {
                let expected = (u16::MAX as f64 * index as f64 / (table.len() - 1) as f64).round();
                (f64::from(value) - expected).abs() <= 1.0
            }),
        },
        ToneReprCurve::Parametric(parameters) => parameters.as_slice() == [1.0],
    }
}

fn profile_curves(
    profile: &ColorProfile,
    is_input: bool,
) -> Result<Vec<Box<dyn ToneCurveEvaluator + Send + Sync>>, IccRgbTransformError> {
    let trcs = separate_trcs(profile)
        .filter(|_| !has_directional_lut(profile, is_input))
        .ok_or_else(|| {
            IccRgbTransformError::Create(
                "explicit PCS adjustments require RGB matrix profiles with separate tone curves"
                    .into(),
            )
        })?;
    trcs.into_iter()
        .map(|trc| {
            if is_input {
                trc.make_linear_evaluator()
            } else {
                trc.make_gamma_evaluator()
            }
            .map_err(|error| IccRgbTransformError::Create(error.to_string()))
        })
        .collect()
}

fn sample_matrix_with_pcs_adjustment(
    input: &ColorProfile,
    output: &ColorProfile,
    options: IccRgbTransformOptions,
    scene_exponent: f64,
    source: &[f32],
    converted: &mut [f32],
) -> Result<(), IccRgbTransformError> {
    let decode = profile_curves(input, true)?;
    let encode = profile_curves(output, false)?;
    if [input, output].iter().any(|profile| {
        profile
            .colorant_matrix()
            .determinant()
            .is_none_or(|det| !det.is_finite() || det.abs() < 1.0e-9)
    }) {
        return Err(IccRgbTransformError::Create(
            "singular ICC colorant matrix".into(),
        ));
    }
    let source_matrix = input.rgb_to_xyz_matrix();
    let output_matrix = output.rgb_to_xyz_matrix();
    let output_inverse = output_matrix.inverse();
    let d50 = Chromaticity::D50.to_xyzd();
    let (scale, offset) = if options.intent == IccRenderingIntent::AbsoluteColorimetric {
        if options.black_point_compensation {
            return Err(IccRgbTransformError::Create(
                "black point compensation requires a relative rendering intent".into(),
            ));
        }
        let a = input.media_white_point.unwrap_or(d50).to_vector_d().v;
        let b = output.media_white_point.unwrap_or(d50).to_vector_d().v;
        if a.into_iter().chain(b).any(|value| !value.is_finite() || value <= 0.0) {
            return Err(IccRgbTransformError::Create(
                "invalid ICC media white point".into(),
            ));
        }
        (std::array::from_fn(|index| a[index] / b[index]), [0.0; 3])
    } else if options.black_point_compensation {
        let output_decode = separate_trcs(output).expect("validated output tone curves");
        let output_black_rgb = output_decode.map(|curve| {
            curve.make_linear_evaluator().map(|curve| f64::from(curve.evaluate_value(0.0)))
        });
        let [r, g, b] = output_black_rgb;
        let curve_error = |error: moxcms::CmsError| IccRgbTransformError::Create(error.to_string());
        let input_black = source_matrix
            .mul_vector(Vector3d {
                v: std::array::from_fn(|i| f64::from(decode[i].evaluate_value(0.0))),
            })
            .v[1];
        let output_black = output_matrix
            .mul_vector(Vector3d {
                v: [
                    r.map_err(curve_error)?,
                    g.map_err(curve_error)?,
                    b.map_err(curve_error)?,
                ],
            })
            .v[1];
        if [input_black, output_black]
            .into_iter()
            .any(|value| !(0.0..1.0).contains(&value))
        {
            return Err(IccRgbTransformError::Create(
                "invalid ICC neutral black point".into(),
            ));
        }
        let scale = (1.0 - output_black) / (1.0 - input_black);
        (
            [scale; 3],
            d50.to_vector_d().v.map(|value| (1.0 - scale) * value),
        )
    } else {
        ([1.0; 3], [0.0; 3])
    };

    for (input, output) in source.chunks_exact(3).zip(converted.chunks_exact_mut(3)) {
        let linear = Vector3d {
            v: std::array::from_fn(|i| f64::from(decode[i].evaluate_value(input[i]))),
        };
        let xyz = source_matrix.mul_vector(linear);
        let contrast = if scene_exponent != 1.0 && xyz.v[1] > 0.0 {
            xyz.v[1].powf(scene_exponent - 1.0)
        } else {
            1.0
        };
        let adjusted = Vector3d {
            v: std::array::from_fn(|i| xyz.v[i] * contrast * scale[i] + offset[i]),
        };
        let rgb = output_inverse.mul_vector(adjusted);
        for (i, value) in output.iter_mut().enumerate() {
            *value = encode[i].evaluate_value(rgb.v[i].clamp(0.0, 1.0) as f32);
        }
    }
    Ok(())
}

fn parse_rgb_profile(
    bytes: &[u8],
    side: &'static str,
    linearize: bool,
    is_input: bool,
) -> Result<ColorProfile, IccRgbTransformError> {
    let invalid = |reason| IccRgbTransformError::Profile { side, reason };
    let mut profile =
        ColorProfile::new_from_slice(bytes).map_err(|error| invalid(error.to_string()))?;
    if profile.color_space != DataColorSpace::Rgb {
        return Err(invalid("expected an RGB profile".into()));
    }
    if !matches!(
        profile.profile_class,
        ProfileClass::InputDevice
            | ProfileClass::DisplayDevice
            | ProfileClass::OutputDevice
            | ProfileClass::ColorSpace
    ) {
        return Err(invalid(
            "expected an ICC device or color-space profile".into(),
        ));
    }
    if linearize {
        if has_directional_lut(&profile, is_input) || separate_trcs(&profile).is_none() {
            return Err(invalid(
                "linearization requires separate RGB tone curves and XYZ colorants".into(),
            ));
        }
        let identity = ToneReprCurve::Lut(Vec::new());
        profile.red_trc = Some(identity.clone());
        profile.green_trc = Some(identity.clone());
        profile.blue_trc = Some(identity);
    }
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("../test-support/icc_rgb_fixture.rs");

    #[test]
    fn absolute_intent_preserves_media_white_and_relative_maps_it() {
        let input = matrix_profile(256, [0.82, 0.85, 0.70], None);
        let output = matrix_profile(256, [0.9642, 1.0, 0.8249], None);
        for (intent, expected) in [
            (IccRenderingIntent::AbsoluteColorimetric, 0.85),
            (IccRenderingIntent::RelativeColorimetric, 1.0),
        ] {
            let bake = IccRgbTransformLut::from_profiles(
                &input,
                &output,
                IccRgbTransformOptions { intent, ..Default::default() },
            )
            .unwrap();
            let white = bake.samples.last().unwrap();
            assert!(
                white.iter().all(|value| (value - expected).abs() < 0.003),
                "{white:?}"
            );
        }
    }

    #[test]
    fn scene_compensation_only_changes_a_declared_cross_state_conversion() {
        let white = [0.9642, 1.0, 0.8249];
        let scene = matrix_profile(256, white, Some(*b"scoe"));
        let print = matrix_profile(256, white, Some(*b"rpoc"));
        let untagged = matrix_profile(256, white, None);
        let automatic = IccRgbTransformOptions::default();
        for (input, output, expected) in [
            (&scene, &print, 0.25_f32.powf(2.2 / 1.9)),
            (&print, &scene, 0.25_f32.powf(1.9 / 2.2)),
            (&scene, &untagged, 0.25),
        ] {
            let bake = IccRgbTransformLut::from_profiles(input, output, automatic).unwrap();
            assert!(bake.sqrt_input);
            let half = (bake.edge.pow(3) / 2) as usize;
            assert!(bake.samples[half].iter().all(|value| (value - expected).abs() < 1.0e-4));
        }
        let enabled = IccRgbTransformOptions {
            scene_compensation: IccSceneCompensation::Enabled,
            ..automatic
        };
        assert!(IccRgbTransformLut::from_profiles(&untagged, &print, enabled).is_err());
    }

    #[test]
    fn black_point_compensation_matches_matrix_profile_shadow_ranges() {
        let input = ColorProfile::new_srgb();
        let mut output = input.clone();
        let source_curve = ToneReprCurve::Lut(vec![0, u16::MAX]);
        let output_curve = ToneReprCurve::Lut(vec![3277, u16::MAX]);
        let mut input = input;
        input.red_trc = Some(source_curve.clone());
        input.green_trc = Some(source_curve.clone());
        input.blue_trc = Some(source_curve);
        output.red_trc = Some(output_curve.clone());
        output.green_trc = Some(output_curve.clone());
        output.blue_trc = Some(output_curve);
        let mut converted = [0.0; 9];
        sample_matrix_with_pcs_adjustment(
            &input,
            &output,
            IccRgbTransformOptions {
                intent: IccRenderingIntent::RelativeColorimetric,
                black_point_compensation: true,
                ..Default::default()
            },
            1.0,
            &[0.0, 0.0, 0.0, 0.25, 0.25, 0.25, 1.0, 1.0, 1.0],
            &mut converted,
        )
        .unwrap();
        let expected = [0.0, 0.0, 0.0, 0.25, 0.25, 0.25, 1.0, 1.0, 1.0];
        assert!(
            converted
                .iter()
                .zip(expected)
                .all(|(actual, expected)| { (actual - expected).abs() <= 0.002 }),
            "{converted:?}"
        );
    }

    #[test]
    fn encoded_rgb_profiles_decode_and_encode_each_side_independently() {
        let payload = srgb_profile();
        let convert = |linearize_input, linearize_output| {
            let lut = IccRgbTransformLut::from_profiles(
                &payload,
                &payload,
                IccRgbTransformOptions {
                    linearize_input,
                    linearize_output,
                    ..Default::default()
                },
            )
            .unwrap();
            let half = (lut.edge / 2 * (lut.edge * lut.edge + lut.edge + 1)) as usize;
            lut.samples[half]
        };
        for (gray, expected) in [
            (convert(false, false), 0.5),
            (convert(false, true), 0.214_041),
            (convert(true, false), 0.537_099),
            (convert(true, true), 0.25),
        ] {
            assert!(
                gray.iter().all(|value| (value - expected).abs() < 1.0e-4),
                "{gray:?}"
            );
        }
    }

    #[test]
    fn rejects_a_bad_destination_before_sampling() {
        let input = ColorProfile::new_srgb().encode().unwrap();
        let error =
            IccRgbTransformLut::from_profiles(&input, b"not ICC", Default::default()).unwrap_err();
        assert!(matches!(
            error,
            IccRgbTransformError::Profile { side: "output", .. }
        ));
    }
}
