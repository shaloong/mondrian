//! COL-23 Color Compressor (`builtin.color_compressor`): clean-room CPU point kernel.
//!
//! This is a new built-in effect, not a dialect of `builtin.gamut_compression`.
//! The existing CMT-08 Gamut Limiter keeps its exact four-property fresh bag,
//! its legacy `amount` dialect, its ops and its pixels byte-for-byte; this
//! effect owns the new `builtin.color_compressor` key instead.
//!
//! Six workbook controls, in schema order, all Float, unitless, animatable,
//! hard range `0..=1`, UI step `0.001`:
//!
//! | parameter | label | default |
//! |---|---|---:|
//! | `target_red` | 目标色红色分量 | 1.0 |
//! | `target_green` | 目标色绿色分量 | 1.0 |
//! | `target_blue` | 目标色蓝色分量 | 1.0 |
//! | `hue_compression` | 压缩色相 | 0.0 |
//! | `saturation_compression` | 压缩饱和度 | 0.0 |
//! | `luminance_compression` | 压缩亮度 | 0.0 |
//!
//! The documented meaning of the workbook control is a colour-consistency
//! tool: processed pixels converge toward one target colour, each axis at
//! `0.5` halfway and at `1` identical to the target. There is no keyer,
//! qualifier, window, histogram, temporal read or implicit falloff: every
//! positive-coverage pixel is processed and isolation remains the caller's
//! existing secondary/mask job. The workbook's one-line "超色域压缩" summary
//! describes a different gamut-squeeze tool and is not implemented here.
//!
//! **Clean-room disclosure.** Every numeric choice below is a Mondrian
//! contract, not an Adobe/Resolve pixel-parity claim. The manual gives only
//! the `0 / 0.5 / 1` convergence endpoints; this module fixes the internal
//! colour model as standard HSL on clamped straight working RGB:
//!
//! 1. All-zero compression strengths are the exact identity: the input RGB
//!    bits are returned untouched (including HDR, negative and non-finite
//!    samples) and the builder emits no op. A hue-only grade whose target is
//!    achromatic is also the identity because an achromatic target has no hue.
//! 2. A pixel whose RGB is non-finite passes through bit-identically for every
//!    grade. A pixel whose clamped alpha is not positive is left untouched;
//!    alpha itself is never written.
//! 3. For a non-identity grade, finite RGB is clamped to `[0, 1]` per channel
//!    before analysis, and outputs stay inside `[0, 1]`. This is a bounded SDR
//!    destination contract: identity keeps extended-range samples, while any
//!    active strength clamps them at the analysis boundary.
//! 4. For in-range RGB, `M = max(r,g,b)`, `m = min(r,g,b)`, `C = M - m`,
//!    `L = (M + m) / 2`. If `C == 0` then `H = 0`, `S = 0`; otherwise the
//!    standard hexagonal hue (red at 0, green at 120, blue at 240, wrapped to
//!    `[0, 360)`) and `S = C / (2L)` for `L <= 0.5`, else `C / (2 - 2L)`.
//!    The inverse is the standard piecewise HSL to RGB formula. All arithmetic
//!    is f32, with no lookup tables, epsilon thresholds or f64.
//! 5. Let the target HSL be `(H_t, S_t, L_t)`; the target is achromatic iff
//!    its chroma `C_t == 0`. For source HSL `(H_s, S_s, L_s)`:
//!    - effective source hue is `H_t` when the source is achromatic, else
//!      `H_s` (a grey has no hue of its own and only takes the target hue when
//!      saturation compression introduces chroma);
//!    - hue: if the target is achromatic or `k_h == 0`, keep the effective
//!      source hue. Otherwise take the shortest signed arc `d` from effective
//!      source hue to `H_t`, in `(-180, +180]` (an exactly opposite target
//!      picks `+180`), and set `H' = (H_eff + k_h * d) mod 360`;
//!    - `S' = S_s + k_s * (S_t - S_s)` and
//!      `L' = L_s + k_l * (L_t - L_s)`.
//!      HSL to RGB then produces the output. The achromatic target makes hue
//!      compression inert rather than treating canonical hue 0 as red.
//! 6. Explicit endpoint shortcuts: with an achromatic target, `k_s == 1` and
//!    `k_l == 1` (any `k_h`) return the validated target RGB bits exactly; for
//!    a chromatic target, all three strengths at `1` do the same. This is the
//!    manual's "identical to Target Color" endpoint without depending on
//!    inverse-HSL rounding. Non-finite input still passes through first.
//! 7. Compression is applied directly to working-space RGB: no decode/encode
//!    transfer function, primaries conversion or white-point step is compiled,
//!    so the kernel, identity and hash are independent of the working colour
//!    space and target RGB is interpreted as normalized working RGB. There is
//!    no colour-picker/eyedropper state, target preset menu, colour-space menu,
//!    qualifier, threshold, distance weight, soft knee or frame analysis.
//!
//! The CPU and fused GPU implementations use the same resolved HSL target.
//! Both operate on straight Float32 pixels with no frame scratch, spatial
//! sampling or history.

use std::hash::{Hash, Hasher};

use mondrian_core::{PropertyValue, TimelineTime};

use crate::{EffectNode, EffectType};

/// The six authored property IDs in schema, workbook and hash order.
pub const COLOR_COMPRESSOR_PARAMETER_IDS: [&str; 6] = [
    "target_red",
    "target_green",
    "target_blue",
    "hue_compression",
    "saturation_compression",
    "luminance_compression",
];

/// Workbook default for each normalized target component (`1.0`, white).
pub const COLOR_COMPRESSOR_DEFAULT_TARGET_COMPONENT: f32 = 1.0;
/// Workbook default for each compression strength (`0.0`, no compression).
pub const COLOR_COMPRESSOR_DEFAULT_COMPRESSION: f32 = 0.0;
/// Inclusive lower hard bound for all six controls.
pub const COLOR_COMPRESSOR_MIN_VALUE: f32 = 0.0;
/// Inclusive upper hard bound for all six controls.
pub const COLOR_COMPRESSOR_MAX_VALUE: f32 = 1.0;
/// Fixed incremental scalar work estimate for the per-pixel HSL grade.
pub const COLOR_COMPRESSOR_ESTIMATED_COST: u32 = 2;

/// The six authored Color Compressor workbook controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorCompressorParameters {
    /// Normalized target red component in `[0, 1]`.
    pub target_red: f32,
    /// Normalized target green component in `[0, 1]`.
    pub target_green: f32,
    /// Normalized target blue component in `[0, 1]`.
    pub target_blue: f32,
    /// Hue compression strength in `[0, 1]`.
    pub hue_compression: f32,
    /// Saturation compression strength in `[0, 1]`.
    pub saturation_compression: f32,
    /// Luminance compression strength in `[0, 1]`.
    pub luminance_compression: f32,
}

impl ColorCompressorParameters {
    /// The documented workbook defaults: white target, all compressions off.
    #[must_use]
    pub const fn documented_defaults() -> Self {
        Self {
            target_red: COLOR_COMPRESSOR_DEFAULT_TARGET_COMPONENT,
            target_green: COLOR_COMPRESSOR_DEFAULT_TARGET_COMPONENT,
            target_blue: COLOR_COMPRESSOR_DEFAULT_TARGET_COMPONENT,
            hue_compression: COLOR_COMPRESSOR_DEFAULT_COMPRESSION,
            saturation_compression: COLOR_COMPRESSOR_DEFAULT_COMPRESSION,
            luminance_compression: COLOR_COMPRESSOR_DEFAULT_COMPRESSION,
        }
    }
}

impl Default for ColorCompressorParameters {
    fn default() -> Self {
        Self::documented_defaults()
    }
}

/// Why Color Compressor controls or a frame could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ColorCompressorError {
    /// Color Compressor controls were requested for a different effect type.
    #[error("Color Compressor controls may only be evaluated on builtin.color_compressor")]
    WrongEffectType,
    /// The bag is missing a canonical `target_*` or `*_compression` key.
    #[error("Color Compressor bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared Float.
    #[error("Color Compressor parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter is NaN or infinite.
    #[error("Color Compressor parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range `0..=1`.
    #[error("Color Compressor parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
}

/// Normalises a finite value's negative zero to positive zero so the same
/// authored value always compares, hashes and renders identically.
fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Validates finiteness before the inclusive range, so NaN and both infinities
/// are [`ColorCompressorError::NonFinite`] and never misreported as out of
/// range. Authored values are never clamped or defaulted: only the zero sign
/// is canonicalised.
fn validate_parameter(parameter: &'static str, value: f32) -> Result<f32, ColorCompressorError> {
    if !value.is_finite() {
        return Err(ColorCompressorError::NonFinite { parameter });
    }
    if !(COLOR_COMPRESSOR_MIN_VALUE..=COLOR_COMPRESSOR_MAX_VALUE).contains(&value) {
        return Err(ColorCompressorError::OutOfRange { parameter });
    }
    Ok(canonical_zero(value))
}

/// Wraps any finite hue into `[0, 360)`, canonicalising zero sign and the
/// rounded `360.0` edge back to `0.0`.
fn wrap_hue(hue: f32) -> f32 {
    let wrapped = hue % 360.0;
    let wrapped = if wrapped < 0.0 {
        wrapped + 360.0
    } else {
        wrapped
    };
    if wrapped >= 360.0 || wrapped == 0.0 {
        0.0
    } else {
        wrapped
    }
}

/// Converts one in-range RGB triple to canonical HSL plus its chroma `M - m`.
///
/// `C == 0` canonicalises an achromatic sample to `H = 0, S = 0` with exact
/// equality and no epsilon; the returned chroma lets the grade tell an
/// achromatic source or target apart without re-deriving `max - min`.
fn rgb_to_hsl(rgb: [f32; 3]) -> ([f32; 3], f32) {
    let [red, green, blue] = rgb;
    let maximum = red.max(green).max(blue);
    let minimum = red.min(green).min(blue);
    let chroma = maximum - minimum;
    let lightness = (maximum + minimum) / 2.0;
    if chroma == 0.0 {
        return ([0.0, 0.0, lightness], chroma);
    }
    let hue = if maximum == red {
        60.0 * ((green - blue) / chroma)
    } else if maximum == green {
        60.0 * ((blue - red) / chroma + 2.0)
    } else {
        60.0 * ((red - green) / chroma + 4.0)
    };
    let saturation = if lightness <= 0.5 {
        chroma / (2.0 * lightness)
    } else {
        chroma / (2.0 - 2.0 * lightness)
    };
    ([wrap_hue(hue), saturation, lightness], chroma)
}

/// Converts canonical HSL to in-range RGB with the standard piecewise formula.
///
/// `S == 0` returns `[L, L, L]` directly. Hue is expected in `[0, 360)`; the
/// final sextant branch also accepts the rounded `H / 60 == 6` edge as red.
fn hsl_to_rgb(hsl: [f32; 3]) -> [f32; 3] {
    let [hue, saturation, lightness] = hsl;
    if saturation == 0.0 {
        return [lightness, lightness, lightness];
    }
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let offset = lightness - chroma / 2.0;
    let hue_sector = hue / 60.0;
    let x = chroma * (1.0 - ((hue_sector % 2.0) - 1.0).abs());
    let [red, green, blue] = if hue_sector < 1.0 {
        [chroma, x, 0.0]
    } else if hue_sector < 2.0 {
        [x, chroma, 0.0]
    } else if hue_sector < 3.0 {
        [0.0, chroma, x]
    } else if hue_sector < 4.0 {
        [0.0, x, chroma]
    } else if hue_sector < 5.0 {
        [x, 0.0, chroma]
    } else {
        [chroma, 0.0, x]
    };
    [red + offset, green + offset, blue + offset]
}

/// A validated, canonical Color Compressor grade with its precomputed target
/// HSL coordinates. It holds no working-space state, temporal state or
/// frame-derived analysis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorCompressorGrade {
    parameters: ColorCompressorParameters,
    target_hsl: [f32; 3],
    target_achromatic: bool,
}

impl ColorCompressorGrade {
    /// Validates and compiles one Color Compressor grade.
    ///
    /// All six controls are validated in schema order, finiteness before the
    /// inclusive `0..=1` range, and negative zero is canonicalised. Nothing is
    /// clamped or defaulted; every control is validated even when the grade is
    /// otherwise the identity.
    ///
    /// # Errors
    ///
    /// Returns [`ColorCompressorError::NonFinite`] or
    /// [`ColorCompressorError::OutOfRange`] naming the first failing
    /// parameter.
    pub fn new(parameters: ColorCompressorParameters) -> Result<Self, ColorCompressorError> {
        let target_red = validate_parameter("target_red", parameters.target_red)?;
        let target_green = validate_parameter("target_green", parameters.target_green)?;
        let target_blue = validate_parameter("target_blue", parameters.target_blue)?;
        let hue_compression = validate_parameter("hue_compression", parameters.hue_compression)?;
        let saturation_compression =
            validate_parameter("saturation_compression", parameters.saturation_compression)?;
        let luminance_compression =
            validate_parameter("luminance_compression", parameters.luminance_compression)?;
        let (target_hsl, target_chroma) = rgb_to_hsl([target_red, target_green, target_blue]);
        Ok(Self {
            parameters: ColorCompressorParameters {
                target_red,
                target_green,
                target_blue,
                hue_compression,
                saturation_compression,
                luminance_compression,
            },
            target_hsl,
            target_achromatic: target_chroma == 0.0,
        })
    }

    /// The canonical validated parameters.
    #[must_use]
    pub const fn parameters(&self) -> &ColorCompressorParameters {
        &self.parameters
    }

    /// The target's precomputed HSL coordinates `(H, S, L)`.
    #[must_use]
    pub const fn target_hsl(&self) -> [f32; 3] {
        self.target_hsl
    }

    /// Whether the target is achromatic (zero chroma, undefined hue).
    #[must_use]
    pub const fn target_is_achromatic(&self) -> bool {
        self.target_achromatic
    }

    /// Whether the configuration is the exact identity: all three compression
    /// strengths are zero, or the target is achromatic and both saturation and
    /// luminance compression are zero (hue compression is inert then).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        let p = &self.parameters;
        (p.hue_compression == 0.0
            && p.saturation_compression == 0.0
            && p.luminance_compression == 0.0)
            || (self.target_achromatic
                && p.saturation_compression == 0.0
                && p.luminance_compression == 0.0)
    }

    /// The target is exact when compression removes all source coordinates
    /// that can affect the result. Hue has no effect at zero saturation.
    fn outputs_target(&self) -> bool {
        let p = &self.parameters;
        (self.target_achromatic || p.hue_compression == 1.0)
            && p.saturation_compression == 1.0
            && p.luminance_compression == 1.0
    }

    /// Compression strengths, exact target RGB and canonical target HSL.
    /// The fourth lanes select identity, constant output and neutral hue.
    #[must_use]
    pub fn gpu_controls(&self) -> [[f32; 4]; 3] {
        let p = &self.parameters;
        let [h, s, l] = self.target_hsl;
        [
            [
                p.hue_compression,
                p.saturation_compression,
                p.luminance_compression,
                f32::from(self.is_identity()),
            ],
            [
                p.target_red,
                p.target_green,
                p.target_blue,
                f32::from(self.outputs_target()),
            ],
            [h, s, l, f32::from(self.target_achromatic)],
        ]
    }

    /// Fixed estimate of the incremental per-pixel scalar work.
    #[must_use]
    pub const fn estimated_cost(&self) -> u32 {
        COLOR_COMPRESSOR_ESTIMATED_COST
    }

    /// Hashes the six canonical control bit patterns in schema order. The
    /// caller writes the op's hash tag; no working-space value is part of the
    /// grade or its payload.
    pub fn hash_state(&self, state: &mut impl Hasher) {
        let p = &self.parameters;
        for value in [
            p.target_red,
            p.target_green,
            p.target_blue,
            p.hue_compression,
            p.saturation_compression,
            p.luminance_compression,
        ] {
            value.to_bits().hash(state);
        }
    }

    /// Applies this grade to one straight working-space RGB pixel.
    ///
    /// The identity, every non-finite RGB triple and an achromatic-target
    /// hue-only grade return the input bits unchanged. Any other grade clamps
    /// finite RGB to `[0, 1]`, converges hue on the shortest arc and saturates
    /// luminance/saturation linearly, and returns target bits exactly at the
    /// full-strength endpoints. Alpha is not part of this entry point and is
    /// never touched by the frame helper.
    #[must_use]
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        if self.is_identity() {
            return rgb;
        }
        if !rgb.iter().all(|channel| channel.is_finite()) {
            return rgb;
        }
        let p = &self.parameters;
        if self.outputs_target() {
            return [p.target_red, p.target_green, p.target_blue];
        }

        let clamped = [
            canonical_zero(rgb[0].clamp(COLOR_COMPRESSOR_MIN_VALUE, COLOR_COMPRESSOR_MAX_VALUE)),
            canonical_zero(rgb[1].clamp(COLOR_COMPRESSOR_MIN_VALUE, COLOR_COMPRESSOR_MAX_VALUE)),
            canonical_zero(rgb[2].clamp(COLOR_COMPRESSOR_MIN_VALUE, COLOR_COMPRESSOR_MAX_VALUE)),
        ];
        let ([source_hue, source_saturation, source_lightness], source_chroma) =
            rgb_to_hsl(clamped);
        let [target_hue, target_saturation, target_lightness] = self.target_hsl;
        let effective_source_hue = if source_chroma == 0.0 {
            target_hue
        } else {
            source_hue
        };

        let hue = if self.target_achromatic || p.hue_compression == 0.0 {
            effective_source_hue
        } else {
            let mut arc = target_hue - effective_source_hue;
            if arc > 180.0 {
                arc -= 360.0;
            } else if arc <= -180.0 {
                arc += 360.0;
            }
            wrap_hue(effective_source_hue + p.hue_compression * arc)
        };
        let saturation =
            source_saturation + p.saturation_compression * (target_saturation - source_saturation);
        let lightness =
            source_lightness + p.luminance_compression * (target_lightness - source_lightness);
        hsl_to_rgb([hue, saturation, lightness])
    }
}

impl Default for ColorCompressorGrade {
    /// The documented workbook defaults compiled for the default parameters.
    fn default() -> Self {
        Self::new(ColorCompressorParameters::default())
            .expect("the documented Color Compressor defaults are in range")
    }
}

/// Definition-stable identity of one builtin Color Compressor parameter.
fn color_compressor_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::ColorCompressor
        .parameter_id(parameter)
        .expect("builtin Color Compressor parameter identity")
}

/// Evaluates a Color Compressor node at `time` and validates every control.
///
/// All six definition-stable parameter IDs are read at the exact authored
/// time; a missing key, wrong value type, non-finite number or value outside
/// `0..=1` fails closed with the first failing parameter named. No value is
/// defaulted, clamped or migrated from another effect.
///
/// # Errors
///
/// Returns [`ColorCompressorError::WrongEffectType`] for another effect and
/// the parameter-named reader/validation error for any malformed bag or value.
pub fn color_compressor_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<ColorCompressorGrade, ColorCompressorError> {
    if effect.effect_type != EffectType::ColorCompressor {
        return Err(ColorCompressorError::WrongEffectType);
    }
    let value = |parameter: &'static str| -> Result<PropertyValue, ColorCompressorError> {
        effect
            .evaluate_parameter(&color_compressor_parameter_id(parameter), time)
            .ok_or(ColorCompressorError::MissingParameter { parameter })
    };
    let number = |parameter: &'static str| -> Result<f32, ColorCompressorError> {
        match value(parameter)? {
            PropertyValue::Float(number) => Ok(number),
            _ => Err(ColorCompressorError::WrongType { parameter }),
        }
    };
    let parameters = ColorCompressorParameters {
        target_red: number("target_red")?,
        target_green: number("target_green")?,
        target_blue: number("target_blue")?,
        hue_compression: number("hue_compression")?,
        saturation_compression: number("saturation_compression")?,
        luminance_compression: number("luminance_compression")?,
    };
    ColorCompressorGrade::new(parameters)
}

/// Keeps Color Compressor authoring errors parameter-named when the generic
/// property-schema gate rejects an out-of-range, non-finite or wrong-type
/// value first. Valid bags return `None` and keep the generic schema message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::ColorCompressor {
        return None;
    }
    color_compressor_grade_from_node(effect, TimelineTime::ZERO)
        .err()
        .map(|error| error.to_string())
}

/// Applies one validated Color Compressor grade in place to a full frame of
/// straight working-space RGBA Float32 pixels.
///
/// This is an independent reference entry; the production CPU point path uses
/// the same [`ColorCompressorGrade::apply`] through the shared controlled point
/// helper. It returns `true` when the dimensions are non-zero and match the
/// pixel buffer (including for the exact identity, which writes nothing);
/// zero dimensions, a width/height overflow or a buffer-length mismatch return
/// `false` without writing anything.
///
/// A pixel participates iff its clamped alpha has positive coverage; alpha is
/// never written and non-finite RGB passes through bit-identically. There is
/// no scratch allocation, temporal read or frame analysis.
pub fn color_compressor_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &ColorCompressorGrade,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return false;
    };
    if pixels.len() != pixel_count {
        return false;
    }
    for pixel in pixels.iter_mut() {
        if !crate::has_positive_coverage(pixel[3].clamp(0.0, 1.0)) {
            continue;
        }
        let rgb = grade.apply([pixel[0], pixel[1], pixel[2]]);
        pixel[0] = rgb[0];
        pixel[1] = rgb[1];
        pixel[2] = rgb[2];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hasher;

    use crate::EffectNodeExt;

    fn parameters(target: [f32; 3], strengths: [f32; 3]) -> ColorCompressorParameters {
        ColorCompressorParameters {
            target_red: target[0],
            target_green: target[1],
            target_blue: target[2],
            hue_compression: strengths[0],
            saturation_compression: strengths[1],
            luminance_compression: strengths[2],
        }
    }

    fn grade(target: [f32; 3], strengths: [f32; 3]) -> ColorCompressorGrade {
        ColorCompressorGrade::new(parameters(target, strengths))
            .expect("valid Color Compressor grade")
    }

    fn with_control(
        mut parameters: ColorCompressorParameters,
        index: usize,
        value: f32,
    ) -> ColorCompressorParameters {
        match index {
            0 => parameters.target_red = value,
            1 => parameters.target_green = value,
            2 => parameters.target_blue = value,
            3 => parameters.hue_compression = value,
            4 => parameters.saturation_compression = value,
            5 => parameters.luminance_compression = value,
            _ => panic!("control index {index} is out of range"),
        }
        parameters
    }

    fn control(parameters: &ColorCompressorParameters, index: usize) -> f32 {
        match index {
            0 => parameters.target_red,
            1 => parameters.target_green,
            2 => parameters.target_blue,
            3 => parameters.hue_compression,
            4 => parameters.saturation_compression,
            5 => parameters.luminance_compression,
            _ => panic!("control index {index} is out of range"),
        }
    }

    fn assert_rgb_near(actual: [f32; 3], expected: [f32; 3], epsilon: f32) {
        for channel in 0..3 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= epsilon,
                "channel {channel}: actual={} expected={} epsilon={epsilon}",
                actual[channel],
                expected[channel]
            );
        }
    }

    fn assert_hsl_near(actual: [f32; 3], expected: [f32; 3]) {
        for channel in 0..3 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 5.0e-5,
                "HSL channel {channel}: actual={} expected={}",
                actual[channel],
                expected[channel]
            );
        }
    }

    fn assert_rgb_bits(actual: [f32; 3], expected: [f32; 3], context: &str) {
        for channel in 0..3 {
            assert_eq!(
                actual[channel].to_bits(),
                expected[channel].to_bits(),
                "{context}: channel {channel} actual={actual:?} expected={expected:?}"
            );
        }
    }

    fn tt(frame: i64) -> TimelineTime {
        TimelineTime::new(frame, 25).expect("time")
    }

    fn path(parameter: &str) -> String {
        EffectType::ColorCompressor.property_path(parameter)
    }

    fn replace_static(
        effect: &EffectNode,
        parameter: &str,
        value: serde_json::Value,
    ) -> EffectNode {
        let mut serialized = serde_json::to_value(effect).expect("serialize effect");
        serialized["properties"]["properties"][path(parameter)]
            .as_object_mut()
            .expect("property object")
            .insert("static_value".to_owned(), value);
        serde_json::from_value(serialized).expect("deserialize effect")
    }

    #[derive(Default)]
    struct RecordingHasher {
        bytes: Vec<u8>,
    }

    impl Hasher for RecordingHasher {
        fn finish(&self) -> u64 {
            0
        }

        fn write(&mut self, bytes: &[u8]) {
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn hash_bytes(grade: &ColorCompressorGrade) -> Vec<u8> {
        let mut hasher = RecordingHasher::default();
        grade.hash_state(&mut hasher);
        hasher.bytes
    }

    #[test]
    fn fused_controls_resolve_identity_and_exact_target_before_dispatch() {
        for (rgb, strengths, identity, constant, neutral) in [
            ([0.5; 3], [1.0, 0.0, 0.0], 1.0, 0.0, 1.0),
            ([0.5; 3], [0.0, 1.0, 1.0], 0.0, 1.0, 1.0),
            ([0.3, 0.7, 0.2], [1.0; 3], 0.0, 1.0, 0.0),
            ([0.3, 0.7, 0.2], [0.5, 1.0, 1.0], 0.0, 0.0, 0.0),
        ] {
            let grade = ColorCompressorGrade::new(parameters(rgb, strengths)).expect("valid grade");
            let [axes, color, hsl] = grade.gpu_controls();
            assert_eq!(axes[..3], strengths);
            assert_eq!(color[..3], rgb);
            assert_eq!(hsl[..3], grade.target_hsl());
            assert_eq!([axes[3], color[3], hsl[3]], [identity, constant, neutral]);
        }
    }

    #[test]
    fn defaults_are_identity_cost_two_and_identity_preserves_input_bits() {
        let defaults = ColorCompressorParameters::default();
        assert_eq!(defaults, ColorCompressorParameters::documented_defaults());
        assert_eq!(defaults, parameters([1.0; 3], [0.0; 3]));

        let default_grade = ColorCompressorGrade::default();
        assert_eq!(default_grade.parameters(), &defaults);
        assert!(default_grade.is_identity());
        assert_eq!(default_grade.estimated_cost(), 2);
        assert_eq!(default_grade.target_hsl(), [0.0, 0.0, 1.0]);
        assert!(default_grade.target_is_achromatic());

        for rgb in [
            [0.8, 0.2, 0.1],
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [2.0, -0.5, 0.25],
            [-3.0, 4.0, -5.0],
            [f32::NAN, 0.2, 0.3],
            [0.2, f32::INFINITY, 0.3],
            [0.2, 0.3, f32::NEG_INFINITY],
        ] {
            let output = default_grade.apply(rgb);
            assert_rgb_bits(output, rgb, "default identity");
        }

        // A target-only edit with all strengths zero is still the exact
        // identity; target values only matter once an axis is active.
        let recoloured = grade([0.2, 0.7, 0.4], [0.0; 3]);
        assert!(recoloured.is_identity());
        assert_eq!(recoloured.estimated_cost(), 2);
        for rgb in [[0.8, 0.2, 0.1], [2.0, -0.5, 0.25], [f32::NAN, 0.2, 0.3]] {
            assert_rgb_bits(recoloured.apply(rgb), rgb, "zero-strength identity");
        }
    }

    #[test]
    fn validation_rejects_non_finite_and_out_of_range_values_per_parameter() {
        for (index, parameter) in COLOR_COMPRESSOR_PARAMETER_IDS.into_iter().enumerate() {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let invalid = with_control(ColorCompressorParameters::default(), index, value);
                let error =
                    ColorCompressorGrade::new(invalid).expect_err("non-finite must be rejected");
                assert_eq!(error, ColorCompressorError::NonFinite { parameter });
                assert!(error.to_string().contains(parameter), "{error}");
            }
            for value in [-0.000_1, 1.000_1, 2.0, -1.0, f32::MAX, f32::MIN] {
                let invalid = with_control(ColorCompressorParameters::default(), index, value);
                let error =
                    ColorCompressorGrade::new(invalid).expect_err("out-of-range must be rejected");
                assert_eq!(error, ColorCompressorError::OutOfRange { parameter });
                assert!(error.to_string().contains(parameter), "{error}");
            }
            // Inclusive endpoints validate.
            for value in [0.0, 1.0] {
                let valid = with_control(ColorCompressorParameters::default(), index, value);
                ColorCompressorGrade::new(valid).expect("endpoint must validate");
            }
        }
    }

    #[test]
    fn negative_zero_is_canonical_and_every_control_validates_even_for_identity() {
        for (index, parameter) in COLOR_COMPRESSOR_PARAMETER_IDS.into_iter().enumerate() {
            let mut negative = ColorCompressorParameters::default();
            if index >= 3 {
                // Start compressions at a non-zero value so the -0 edit is meaningful.
                negative = with_control(negative, index, 0.5);
            }
            negative = with_control(negative, index, -0.0);
            let positive = with_control(negative, index, 0.0);

            let negative_grade = ColorCompressorGrade::new(negative).expect("negative zero grade");
            let positive_grade = ColorCompressorGrade::new(positive).expect("positive zero grade");
            assert_eq!(negative_grade, positive_grade, "{parameter}");
            assert_eq!(
                control(negative_grade.parameters(), index).to_bits(),
                0,
                "{parameter}"
            );
            assert_eq!(
                hash_bytes(&negative_grade),
                hash_bytes(&positive_grade),
                "{parameter}"
            );
        }

        // Invalid targets still fail at all-zero strengths: validation is never
        // skipped because the grade happens to be the identity.
        let invalid_target = grade_or_error([2.0, 1.0, 1.0], [0.0; 3]);
        assert_eq!(
            invalid_target,
            Err(ColorCompressorError::OutOfRange { parameter: "target_red" })
        );
        // An achromatic target with hue-only compression is identity, yet a bad
        // luminance strength is still rejected.
        let invalid_inert = grade_or_error([0.5, 0.5, 0.5], [1.0, 0.0, 2.0]);
        assert_eq!(
            invalid_inert,
            Err(ColorCompressorError::OutOfRange { parameter: "luminance_compression" })
        );
    }

    fn grade_or_error(
        target: [f32; 3],
        strengths: [f32; 3],
    ) -> Result<ColorCompressorGrade, ColorCompressorError> {
        ColorCompressorGrade::new(parameters(target, strengths))
    }

    #[test]
    fn hsl_conversion_round_trips_primaries_secondaries_neutrals_and_midpoint() {
        for (rgb, expected_hsl) in [
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.5]),
            ([0.0, 1.0, 0.0], [120.0, 1.0, 0.5]),
            ([0.0, 0.0, 1.0], [240.0, 1.0, 0.5]),
            ([1.0, 1.0, 0.0], [60.0, 1.0, 0.5]),
            ([0.0, 1.0, 1.0], [180.0, 1.0, 0.5]),
            ([1.0, 0.0, 1.0], [300.0, 1.0, 0.5]),
            ([1.0, 1.0, 1.0], [0.0, 0.0, 1.0]),
            ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
            ([0.5, 0.5, 0.5], [0.0, 0.0, 0.5]),
            ([0.25, 0.25, 0.25], [0.0, 0.0, 0.25]),
        ] {
            let (hsl, _) = rgb_to_hsl(rgb);
            assert_hsl_near(hsl, expected_hsl);
            assert_rgb_near(hsl_to_rgb(hsl), rgb, 2.0e-5);
        }
        for rgb in [
            [0.2, 0.6, 0.9],
            [0.9, 0.3, 0.7],
            [0.1, 0.4, 0.2],
            [0.75, 0.18, 0.42],
            [0.03, 0.97, 0.52],
        ] {
            let (hsl, _) = rgb_to_hsl(rgb);
            assert_rgb_near(hsl_to_rgb(hsl), rgb, 2.0e-5);
        }

        let source = [0.8, 0.2, 0.1];
        let target = [0.9, 0.1, 0.1];
        let (source_hsl, _) = rgb_to_hsl(source);
        let (target_hsl, _) = rgb_to_hsl(target);
        assert_hsl_near(source_hsl, [8.571_429, 0.777_778, 0.45]);
        assert_hsl_near(target_hsl, [0.0, 0.8, 0.5]);

        let grader = grade(target, [0.5, 0.5, 0.5]);
        assert_eq!(grader.target_hsl(), target_hsl);
        let midpoint = grader.apply(source);
        assert_rgb_near(midpoint, [0.849_722, 0.153_810, 0.100_278], 2.0e-5);
        let (midpoint_hsl, _) = rgb_to_hsl(midpoint);
        assert_hsl_near(midpoint_hsl, [4.285_714, 0.788_889, 0.475]);
    }

    #[test]
    fn golden_vectors_match_the_documented_contract() {
        for (source, target, strengths, expected) in [
            (
                [0.8, 0.2, 0.1],
                [0.9, 0.1, 0.1],
                [0.5, 0.5, 0.5],
                [0.849_722, 0.153_810, 0.100_278],
            ),
            (
                [0.8, 0.2, 0.1],
                [1.0, 1.0, 1.0],
                [0.0, 0.5, 0.0],
                [0.625, 0.325, 0.275],
            ),
            (
                [0.8, 0.2, 0.1],
                [1.0, 1.0, 1.0],
                [0.0, 0.0, 0.5],
                [0.938_889, 0.572_222, 0.511_111],
            ),
            (
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
                [0.5, 0.0, 0.0],
                [1.0, 0.0, 1.0],
            ),
            (
                [1.0, 0.0, 0.166_667],
                [1.0, 0.166_667, 0.0],
                [0.5, 0.0, 0.0],
                [1.0, 0.0, 0.0],
            ),
            (
                [0.5, 0.5, 0.5],
                [1.0, 0.0, 0.0],
                [1.0, 0.5, 0.0],
                [0.75, 0.25, 0.25],
            ),
        ] {
            let actual = grade(target, strengths).apply(source);
            assert_rgb_near(actual, expected, 2.0e-5);
        }

        // Full strength is the target's f32 bits exactly, not an inverse-HSL
        // approximation.
        let target = [0.9_f32, 0.1, 0.1];
        let full = grade(target, [1.0; 3]);
        for source in [
            [0.8, 0.2, 0.1],
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.13, 0.77, 0.42],
        ] {
            assert_rgb_bits(full.apply(source), target, "full-strength target bits");
        }

        // Default white target with hue compression only is the identity and
        // emits nothing; changing only the target cannot wake it.
        let white_hue_only = grade([1.0, 1.0, 1.0], [1.0, 0.0, 0.0]);
        assert!(white_hue_only.is_identity());
        let source = [0.8, 0.2, 0.1];
        assert_rgb_bits(
            white_hue_only.apply(source),
            source,
            "white hue-only identity",
        );
    }

    #[test]
    fn each_axis_interpolates_linearly_and_only_its_own_coordinate() {
        let source = [0.8, 0.2, 0.1];
        let target = [0.9, 0.1, 0.1];
        let (source_hsl, _) = rgb_to_hsl(source);
        let (target_hsl, _) = rgb_to_hsl(target);

        let hue_half = grade(target, [0.5, 0.0, 0.0]).apply(source);
        let (hsl, _) = rgb_to_hsl(hue_half);
        assert_hsl_near(
            hsl,
            [
                source_hsl[0] + 0.5 * (target_hsl[0] - source_hsl[0]),
                source_hsl[1],
                source_hsl[2],
            ],
        );
        let hue_full = grade(target, [1.0, 0.0, 0.0]).apply(source);
        let (hsl, _) = rgb_to_hsl(hue_full);
        assert_hsl_near(hsl, [target_hsl[0], source_hsl[1], source_hsl[2]]);

        let saturation_half = grade(target, [0.0, 0.5, 0.0]).apply(source);
        let (hsl, _) = rgb_to_hsl(saturation_half);
        assert_hsl_near(
            hsl,
            [
                source_hsl[0],
                source_hsl[1] + 0.5 * (target_hsl[1] - source_hsl[1]),
                source_hsl[2],
            ],
        );
        let saturation_full = grade(target, [0.0, 1.0, 0.0]).apply(source);
        let (hsl, _) = rgb_to_hsl(saturation_full);
        assert_hsl_near(hsl, [source_hsl[0], target_hsl[1], source_hsl[2]]);

        let luminance_half = grade(target, [0.0, 0.0, 0.5]).apply(source);
        let (hsl, _) = rgb_to_hsl(luminance_half);
        assert_hsl_near(
            hsl,
            [
                source_hsl[0],
                source_hsl[1],
                source_hsl[2] + 0.5 * (target_hsl[2] - source_hsl[2]),
            ],
        );
        let luminance_full = grade(target, [0.0, 0.0, 1.0]).apply(source);
        let (hsl, _) = rgb_to_hsl(luminance_full);
        assert_hsl_near(hsl, [source_hsl[0], source_hsl[1], target_hsl[2]]);

        // A strength of zero on the other axes keeps those coordinates at the
        // source values; a target-only edit emits no pixel change.
        for (axis, half, full) in [
            (0, hue_half, hue_full),
            (1, saturation_half, saturation_full),
            (2, luminance_half, luminance_full),
        ] {
            assert_ne!(half, source, "axis {axis} half changes pixels");
            assert_ne!(full, half, "axis {axis} full differs from half");
        }
    }

    #[test]
    fn hue_uses_shortest_arc_wraps_and_deterministic_opposite_tie() {
        // 240 -> 0 takes the +120 shortest arc via 300, not the -240 long way.
        assert_rgb_near(
            grade([1.0, 0.0, 0.0], [0.5, 0.0, 0.0]).apply([0.0, 0.0, 1.0]),
            [1.0, 0.0, 1.0],
            2.0e-5,
        );
        // 240 -> 300 (magenta) half lands at exactly 270.
        assert_rgb_near(
            grade([1.0, 0.0, 1.0], [0.5, 0.0, 0.0]).apply([0.0, 0.0, 1.0]),
            [0.5, 0.0, 1.0],
            2.0e-5,
        );
        // 350 -> 10 and 10 -> 350 both take the 20-degree wrap and land on 0.
        let around_zero = [1.0, 0.0, 0.166_667];
        let after_zero = [1.0, 0.166_667, 0.0];
        assert_rgb_near(
            grade(after_zero, [0.5, 0.0, 0.0]).apply(around_zero),
            [1.0, 0.0, 0.0],
            2.0e-5,
        );
        assert_rgb_near(
            grade(around_zero, [0.5, 0.0, 0.0]).apply(after_zero),
            [1.0, 0.0, 0.0],
            2.0e-5,
        );
        // Full hue-only compression reaches the target hue while keeping the
        // source saturation and lightness.
        assert_rgb_near(
            grade([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]).apply([0.0, 0.0, 1.0]),
            [1.0, 0.0, 0.0],
            2.0e-5,
        );
        // Exactly opposite hues: 0 -> 180 keeps +180 (90 at half); 180 -> 0
        // maps -180 to +180 first (270 at half). The two directions therefore
        // land on different, deterministic half-way hues.
        assert_rgb_near(
            grade([0.0, 1.0, 1.0], [0.5, 0.0, 0.0]).apply([1.0, 0.0, 0.0]),
            [0.5, 1.0, 0.0],
            2.0e-5,
        );
        assert_rgb_near(
            grade([1.0, 0.0, 0.0], [0.5, 0.0, 0.0]).apply([0.0, 1.0, 1.0]),
            [0.5, 0.0, 1.0],
            2.0e-5,
        );
        // Equal hues do not move.
        let red = [1.0, 0.0, 0.0];
        assert_rgb_near(grade(red, [0.5, 0.0, 0.0]).apply(red), red, 2.0e-5);
        // White/black/grey source with only hue compression stays grey: hue
        // alone cannot introduce chroma.
        for grey in [[0.0, 0.0, 0.0], [0.5, 0.5, 0.5], [1.0, 1.0, 1.0]] {
            assert_rgb_near(
                grade([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]).apply(grey),
                grey,
                1.0e-6,
            );
        }
    }

    #[test]
    fn achromatic_sources_targets_and_black_white_endpoints_follow_the_contract() {
        let grey = [0.5, 0.5, 0.5];
        let red = [1.0, 0.0, 0.0];
        // Hue-only on grey cannot wake colour.
        let hue_only = grade(red, [1.0, 0.0, 0.0]);
        assert!(
            !hue_only.is_identity(),
            "chromatic target hue-only is a real op"
        );
        assert_rgb_bits(hue_only.apply(grey), grey, "grey hue-only unchanged");
        // Saturation compression on a grey takes the target hue.
        assert_rgb_near(
            grade(red, [0.0, 0.5, 0.0]).apply(grey),
            [0.75, 0.25, 0.25],
            2.0e-5,
        );
        assert_rgb_bits(
            grade(red, [0.0, 1.0, 0.0]).apply(grey),
            red,
            "grey saturation full",
        );
        // Saturation-only default white target turns the source grey at its
        // own luminance; hue compression is inert.
        let white_target = [1.0, 1.0, 1.0];
        let orange = [0.8, 0.2, 0.1];
        let grey_at_source_luma = [0.45, 0.45, 0.45];
        for strengths in [[0.0, 1.0, 0.0], [1.0, 1.0, 0.0]] {
            let grader = grade(white_target, strengths);
            assert!(!grader.is_identity());
            assert_rgb_near(grader.apply(orange), grey_at_source_luma, 2.0e-5);
        }
        // An achromatic target of any neutral value makes hue-only compression
        // exactly the identity (no op).
        for neutral in [0.0_f32, 0.25, 0.5, 1.0] {
            let target = [neutral, neutral, neutral];
            let hue_only = grade(target, [1.0, 0.0, 0.0]);
            assert!(hue_only.target_is_achromatic());
            assert!(
                hue_only.is_identity(),
                "neutral target {neutral} hue-only identity"
            );
            assert_rgb_bits(
                hue_only.apply(orange),
                orange,
                "neutral target hue-only bits",
            );
            // Luminance-only toward a neutral moves lightness, keeping chroma.
            let lit = grade(target, [0.0, 0.0, 1.0]);
            assert!(!lit.is_identity());
            let (hsl, _) = rgb_to_hsl(lit.apply(orange));
            assert!(
                (hsl[2] - neutral).abs() <= 2.0e-5,
                "luminance reaches neutral target L"
            );
        }
        // Saturation cannot change black or white: their chroma envelope is 0.
        for endpoint in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]] {
            let grader = grade(red, [0.0, 1.0, 0.0]);
            assert_rgb_near(grader.apply(endpoint), endpoint, 1.0e-6);
        }
        // Luminance alone darkens black to a neutral at the target L, and can
        // introduce the target hue once saturation also compresses.
        assert_rgb_near(
            grade(red, [0.0, 0.0, 0.5]).apply([0.0, 0.0, 0.0]),
            [0.25, 0.25, 0.25],
            2.0e-5,
        );
        assert_rgb_near(
            grade(red, [0.0, 1.0, 0.5]).apply([0.0, 0.0, 0.0]),
            [0.5, 0.0, 0.0],
            2.0e-5,
        );
        // White with luminance-only half toward red lands at L = 0.75 grey.
        assert_rgb_near(
            grade(red, [0.0, 0.0, 0.5]).apply([1.0, 1.0, 1.0]),
            [0.75, 0.75, 0.75],
            2.0e-5,
        );
    }

    #[test]
    fn full_strength_shortcuts_return_target_bits_including_achromatic_targets() {
        let target = [0.9_f32, 0.1, 0.1];
        let full = grade(target, [1.0; 3]);
        for source in [[0.8, 0.2, 0.1], [0.0, 0.0, 0.0], [0.25, 0.5, 0.75]] {
            assert_rgb_bits(full.apply(source), target, "chromatic all-full target bits");
        }
        // Achromatic target with saturation and luminance full returns the
        // target bits for every hue strength.
        for neutral in [0.0_f32, 0.25, 0.5, 1.0] {
            let neutral_target = [neutral, neutral, neutral];
            for hue in [0.0, 0.25, 0.5, 1.0] {
                let grader = grade(neutral_target, [hue, 1.0, 1.0]);
                assert!(!grader.is_identity());
                assert_rgb_bits(
                    grader.apply([0.8, 0.2, 0.1]),
                    neutral_target,
                    "achromatic full saturation+luminance target bits",
                );
            }
        }
        // A chromatic target needs all three strengths at 1 for the shortcut.
        let not_shortcut = grade([1.0, 0.0, 0.0], [0.5, 1.0, 1.0]);
        let actual = not_shortcut.apply([0.8, 0.2, 0.1]);
        assert_rgb_near(actual, [1.0, 0.071_429, 0.0], 5.0e-5);
        assert_ne!(actual, [1.0, 0.0, 0.0], "half hue keeps a hue arc");
        // Non-finite input wins over the full-strength shortcut.
        let nonfinite = [f32::NAN, 0.2, 0.3];
        assert_rgb_bits(
            full.apply(nonfinite),
            nonfinite,
            "non-finite beats full shortcut",
        );
    }

    #[test]
    fn non_identity_clamps_extended_rgb_and_outputs_stay_bounded() {
        let grader = grade([0.2, 0.4, 0.6], [0.3, 0.7, 0.5]);
        let clamped = [1.0, 0.0, 0.6];
        assert_rgb_bits(
            grader.apply([1.5, -0.25, 0.6]),
            grader.apply(clamped),
            "clamp equivalence",
        );
        assert_rgb_bits(
            grader.apply([f32::MAX, f32::MIN, 0.0]),
            grader.apply([1.0, 0.0, 0.0]),
            "extreme clamp",
        );
        assert_rgb_bits(
            grader.apply([-0.0, 0.3, 0.2]),
            grader.apply([0.0, 0.3, 0.2]),
            "clamped zero sign",
        );

        for source in [
            [2.5, -1.0, 0.4],
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.0, 0.5, 1.0],
            [0.2, 0.4, 0.6],
            [0.9, 0.1, 0.1],
            [0.8, 0.2, 0.1],
        ] {
            for target in [
                [0.0, 0.0, 0.0],
                [1.0, 1.0, 1.0],
                [0.9, 0.1, 0.1],
                [0.2, 0.4, 0.6],
                [0.25, 0.25, 0.25],
            ] {
                for strengths in [
                    [0.5, 0.5, 0.5],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.0, 1.0],
                    [1.0, 1.0, 1.0],
                    [0.2, 0.8, 0.4],
                ] {
                    let grader = grade(target, strengths);
                    if grader.is_identity() {
                        // An achromatic target with only hue compression is the
                        // exact identity: extended-range samples pass through raw.
                        continue;
                    }
                    let output = grader.apply(source);
                    for channel in output {
                        assert!(
                            channel.is_finite() && (0.0..=1.0).contains(&channel),
                            "source={source:?} target={target:?} strengths={strengths:?} -> {output:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn non_finite_rgb_passes_through_every_active_grade() {
        let grades = [
            grade([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
            grade([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            grade([0.2, 0.4, 0.6], [0.3, 0.7, 0.5]),
            grade([1.0, 1.0, 1.0], [0.2, 1.0, 1.0]),
            grade([0.9, 0.1, 0.1], [1.0, 1.0, 1.0]),
        ];
        for grader in grades {
            assert!(!grader.is_identity());
            for input in [
                [f32::NAN, 0.2, 0.3],
                [0.2, f32::NAN, 0.3],
                [0.2, 0.3, f32::NAN],
                [f32::INFINITY, 0.2, 0.3],
                [0.2, f32::NEG_INFINITY, 0.3],
                [0.2, 0.3, f32::INFINITY],
            ] {
                assert_rgb_bits(grader.apply(input), input, "non-finite RGB passthrough");
            }
        }
    }

    #[test]
    fn frame_entry_gates_alpha_preserves_alpha_and_passes_non_finite_rgb() {
        // Saturation-only toward white turns orange into grey at its own L.
        let grader = grade([1.0, 1.0, 1.0], [0.0, 1.0, 0.0]);
        let expected = grader.apply([0.8, 0.2, 0.1]);
        let orange = [0.8_f32, 0.2, 0.1];
        let mut pixels = [
            [orange[0], orange[1], orange[2], 1.0],
            [orange[0], orange[1], orange[2], 0.0],
            [orange[0], orange[1], orange[2], -0.25],
            [orange[0], orange[1], orange[2], f32::NAN],
            [orange[0], orange[1], orange[2], f32::MIN_POSITIVE],
            [orange[0], orange[1], orange[2], 1.5],
            [f32::NAN, 0.2, 0.3, 1.0],
            [0.8, f32::INFINITY, 0.1, 0.5],
            [orange[0], orange[1], orange[2], 2.0e-8],
        ];
        let original = pixels;
        assert!(color_compressor_frame_f32(&mut pixels, 9, 1, &grader));

        for index in [0, 4, 5, 8] {
            assert_rgb_bits(
                [pixels[index][0], pixels[index][1], pixels[index][2]],
                expected,
                "positive coverage processed",
            );
            assert_eq!(
                pixels[index][3].to_bits(),
                original[index][3].to_bits(),
                "alpha bit preserved for pixel {index}"
            );
        }
        for index in [1, 2, 3] {
            for channel in 0..4 {
                assert_eq!(
                    pixels[index][channel].to_bits(),
                    original[index][channel].to_bits(),
                    "non-positive coverage pixel {index} channel {channel} untouched"
                );
            }
        }
        for index in [6, 7] {
            for channel in 0..4 {
                assert_eq!(
                    pixels[index][channel].to_bits(),
                    original[index][channel].to_bits(),
                    "non-finite RGB pixel {index} channel {channel} untouched"
                );
            }
        }

        // Valid dimensions with the identity accept the frame and write nothing.
        let identity = ColorCompressorGrade::default();
        let mut untouched = original;
        assert!(color_compressor_frame_f32(&mut untouched, 3, 3, &identity));
        for index in 0..original.len() {
            for channel in 0..4 {
                assert_eq!(
                    untouched[index][channel].to_bits(),
                    original[index][channel].to_bits()
                );
            }
        }
    }

    #[test]
    fn frame_entry_rejects_empty_overflow_and_mismatched_dimensions_without_writes() {
        let grader = grade([0.9, 0.1, 0.1], [0.5, 0.5, 0.5]);
        let pixels = [[0.8_f32, 0.2, 0.1, 1.0]; 6];

        let mut buffer = pixels;
        assert!(!color_compressor_frame_f32(&mut buffer, 0, 3, &grader));
        assert_eq!(buffer, pixels, "zero width writes nothing");
        assert!(!color_compressor_frame_f32(&mut buffer, 3, 0, &grader));
        assert_eq!(buffer, pixels, "zero height writes nothing");
        assert!(!color_compressor_frame_f32(
            &mut buffer,
            usize::MAX,
            2,
            &grader
        ));
        assert_eq!(buffer, pixels, "overflowing dimensions write nothing");
        assert!(!color_compressor_frame_f32(&mut buffer, 2, 4, &grader));
        assert_eq!(buffer, pixels, "short buffer writes nothing");
        assert!(!color_compressor_frame_f32(&mut buffer, 2, 2, &grader));
        assert_eq!(buffer, pixels, "long buffer writes nothing");

        // A valid 2x3 frame is processed deterministically and repeatedly.
        let mut first = pixels;
        let mut second = pixels;
        assert!(color_compressor_frame_f32(&mut first, 2, 3, &grader));
        assert!(color_compressor_frame_f32(&mut second, 2, 3, &grader));
        assert_eq!(first, second);
        let expected = grader.apply([0.8, 0.2, 0.1]);
        for pixel in first {
            assert_rgb_bits(
                [pixel[0], pixel[1], pixel[2]],
                expected,
                "frame deterministic",
            );
            assert_eq!(pixel[3], 1.0);
        }
    }

    #[test]
    fn hash_state_covers_all_six_controls_in_schema_order_and_canonical_zero() {
        let grader = grade([0.2, 0.4, 0.6], [0.3, 0.7, 0.5]);
        let bytes = hash_bytes(&grader);
        assert_eq!(bytes.len(), 24, "six f32 bit patterns");
        let parameters = grader.parameters();
        let expected = [
            parameters.target_red,
            parameters.target_green,
            parameters.target_blue,
            parameters.hue_compression,
            parameters.saturation_compression,
            parameters.luminance_compression,
        ]
        .into_iter()
        .flat_map(|value| value.to_bits().to_ne_bytes())
        .collect::<Vec<_>>();
        assert_eq!(bytes, expected, "schema-order canonical f32 bits");
        assert_eq!(hash_bytes(&ColorCompressorGrade::default()).len(), 24);

        let baseline = hash_bytes(&grader);
        for (index, parameter) in COLOR_COMPRESSOR_PARAMETER_IDS.into_iter().enumerate() {
            for value in [0.1, 0.55, 0.91] {
                let changed = with_control(*parameters, index, value);
                let changed = ColorCompressorGrade::new(changed).expect("changed grade");
                assert_ne!(
                    hash_bytes(&changed),
                    baseline,
                    "{parameter} changed but hash did not"
                );
            }
        }
    }

    #[test]
    fn grade_from_node_requires_exact_six_typed_valid_values_at_the_authored_time() {
        let fresh = EffectNode::with_defaults(EffectType::ColorCompressor);
        assert_eq!(
            color_compressor_grade_from_node(&fresh, tt(0)).expect("defaults"),
            ColorCompressorGrade::default()
        );
        let other = EffectNode::with_defaults(EffectType::BasicCorrection);
        assert_eq!(
            color_compressor_grade_from_node(&other, tt(0)),
            Err(ColorCompressorError::WrongEffectType)
        );
        assert_eq!(authored_validation_reason(&other), None);

        for parameter in COLOR_COMPRESSOR_PARAMETER_IDS {
            // Missing key names itself.
            let mut missing = fresh.clone();
            assert!(missing.properties.remove_property(&path(parameter)).is_some());
            let error = color_compressor_grade_from_node(&missing, tt(0)).expect_err("missing");
            assert_eq!(error, ColorCompressorError::MissingParameter { parameter });
            assert!(error.to_string().contains(parameter));
            assert!(authored_validation_reason(&missing).expect("reason").contains(parameter));

            // Wrong value type names itself.
            let wrong_type = replace_static(&fresh, parameter, serde_json::json!({"Bool": true}));
            let error =
                color_compressor_grade_from_node(&wrong_type, tt(0)).expect_err("wrong type");
            assert_eq!(error, ColorCompressorError::WrongType { parameter });
            assert!(authored_validation_reason(&wrong_type).expect("reason").contains(parameter));

            // Both infinities (JSON 1e39 maps to f32 infinity) are NonFinite.
            for raw in [1.0e39_f64, -1.0e39_f64] {
                let nonfinite =
                    replace_static(&fresh, parameter, serde_json::json!({"Float": raw}));
                let error =
                    color_compressor_grade_from_node(&nonfinite, tt(0)).expect_err("non-finite");
                assert_eq!(error, ColorCompressorError::NonFinite { parameter });
            }
            // Out-of-range values are OutOfRange and never clamped.
            for raw in [-0.000_1_f64, 1.000_1_f64, 2.0_f64, -1.0_f64] {
                let out_of_range =
                    replace_static(&fresh, parameter, serde_json::json!({"Float": raw}));
                let error =
                    color_compressor_grade_from_node(&out_of_range, tt(0)).expect_err("range");
                assert_eq!(error, ColorCompressorError::OutOfRange { parameter });
                assert!(error.to_string().contains(parameter));
            }
        }
        assert_eq!(authored_validation_reason(&fresh), None);
    }
}
