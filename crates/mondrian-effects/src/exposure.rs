//! Validated exposure / offset / gamma grade used by the additive
//! `basic_correction` v2 dialect.
//!
//! All scalar arithmetic is f32. The direct path is scene-linear; the optional
//! bypass path is an explicitly Mondrian-defined, odd-symmetric extension of
//! the standard piecewise sRGB transfer applied around the same stages.

use std::fmt;

use mondrian_core::{ParameterId, PropertyValue, TimelineTime};

use crate::coverage::has_positive_coverage;
use crate::{EffectNode, EffectType};

/// Stable ids of the legacy Basic Correction properties.
pub const BASIC_CORRECTION_LEGACY_PARAMETER_IDS: [&str; 3] = ["exposure", "contrast", "saturation"];

/// The structural v2 marker. Its presence selects the exposure dialect.
pub const EXPOSURE_CHANNELS_PARAMETER: &str = "exposure_channels";

/// The non-legacy Basic Correction v2 properties in display order.
pub const EXPOSURE_V2_PARAMETER_IDS: [&str; 14] = [
    "exposure_channels",
    "master_exposure",
    "master_offset",
    "master_gamma",
    "red_exposure",
    "red_offset",
    "red_gamma",
    "green_exposure",
    "green_offset",
    "green_gamma",
    "blue_exposure",
    "blue_offset",
    "blue_gamma",
    "bypass_linear_light",
];

/// Inclusive hard ranges for the exposure v2 numeric controls.
pub const EXPOSURE_STOPS_MIN: f32 = -100.0;
pub const EXPOSURE_STOPS_MAX: f32 = 100.0;
pub const EXPOSURE_OFFSET_MIN: f32 = -2.0;
pub const EXPOSURE_OFFSET_MAX: f32 = 2.0;
pub const EXPOSURE_GAMMA_MIN: f32 = 0.1;
pub const EXPOSURE_GAMMA_MAX: f32 = 10.0;

/// Bypass-path extended-domain clamp endpoint; equal to `f32::MAX`.
pub const EXPOSURE_F32_MAX: f32 = 3.402_823_5e38;

/// Channel-stage selection for exposure v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureChannels {
    Master,
    IndividualChannels,
}

impl ExposureChannels {
    /// Stable enum key used by authored properties.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::IndividualChannels => "individual_channels",
        }
    }

    /// Parse an authored enum key. Unknown and missing keys are errors.
    pub fn from_key(key: &str) -> Result<Self, ExposureError> {
        match key {
            "master" => Ok(Self::Master),
            "individual_channels" => Ok(Self::IndividualChannels),
            _ => Err(ExposureError::new(
                EXPOSURE_CHANNELS_PARAMETER,
                "expected `master` or `individual_channels`",
            )),
        }
    }
}

/// Stable identities for the twelve numeric exposure v2 controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureStageNumber {
    MasterExposure,
    MasterOffset,
    MasterGamma,
    RedExposure,
    RedOffset,
    RedGamma,
    GreenExposure,
    GreenOffset,
    GreenGamma,
    BlueExposure,
    BlueOffset,
    BlueGamma,
}

impl ExposureStageNumber {
    pub const ALL: [Self; 12] = [
        Self::MasterExposure,
        Self::MasterOffset,
        Self::MasterGamma,
        Self::RedExposure,
        Self::RedOffset,
        Self::RedGamma,
        Self::GreenExposure,
        Self::GreenOffset,
        Self::GreenGamma,
        Self::BlueExposure,
        Self::BlueOffset,
        Self::BlueGamma,
    ];

    /// Parameter name without the built-in namespace.
    pub const fn parameter_name(self) -> &'static str {
        match self {
            Self::MasterExposure => "master_exposure",
            Self::MasterOffset => "master_offset",
            Self::MasterGamma => "master_gamma",
            Self::RedExposure => "red_exposure",
            Self::RedOffset => "red_offset",
            Self::RedGamma => "red_gamma",
            Self::GreenExposure => "green_exposure",
            Self::GreenOffset => "green_offset",
            Self::GreenGamma => "green_gamma",
            Self::BlueExposure => "blue_exposure",
            Self::BlueOffset => "blue_offset",
            Self::BlueGamma => "blue_gamma",
        }
    }

    /// Definition-stable parameter identity.
    pub fn parameter_id(self) -> ParameterId {
        builtin_parameter_id(self.parameter_name())
    }

    /// Default value that leaves this exposure control neutral.
    pub const fn neutral(self) -> f32 {
        match self {
            Self::MasterExposure
            | Self::MasterOffset
            | Self::RedExposure
            | Self::RedOffset
            | Self::GreenExposure
            | Self::GreenOffset
            | Self::BlueExposure
            | Self::BlueOffset => 0.0,
            Self::MasterGamma | Self::RedGamma | Self::GreenGamma | Self::BlueGamma => 1.0,
        }
    }

    /// Inclusive lower bound for the selected stage control.
    pub const fn min(self) -> f32 {
        match self {
            Self::MasterExposure | Self::RedExposure | Self::GreenExposure | Self::BlueExposure => {
                EXPOSURE_STOPS_MIN
            }
            Self::MasterOffset | Self::RedOffset | Self::GreenOffset | Self::BlueOffset => {
                EXPOSURE_OFFSET_MIN
            }
            Self::MasterGamma | Self::RedGamma | Self::GreenGamma | Self::BlueGamma => {
                EXPOSURE_GAMMA_MIN
            }
        }
    }

    /// Inclusive upper bound for the selected stage control.
    pub const fn max(self) -> f32 {
        match self {
            Self::MasterExposure | Self::RedExposure | Self::GreenExposure | Self::BlueExposure => {
                EXPOSURE_STOPS_MAX
            }
            Self::MasterOffset | Self::RedOffset | Self::GreenOffset | Self::BlueOffset => {
                EXPOSURE_OFFSET_MAX
            }
            Self::MasterGamma | Self::RedGamma | Self::GreenGamma | Self::BlueGamma => {
                EXPOSURE_GAMMA_MAX
            }
        }
    }
}

/// Definition-stable identity for a Basic Correction parameter.
pub fn builtin_parameter_id(parameter: &str) -> ParameterId {
    EffectType::BasicCorrection
        .parameter_id(parameter)
        .expect("built-in Basic Correction parameter names are valid identities")
}

/// A stable, parameter-specific validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposureError {
    parameter: String,
    message: &'static str,
}

impl ExposureError {
    fn new(parameter: &str, message: &'static str) -> Self {
        Self { parameter: parameter.to_owned(), message }
    }

    fn number(number: ExposureStageNumber, message: &'static str) -> Self {
        Self::new(number.parameter_id().as_str(), message)
    }

    /// The offending authored parameter identity.
    pub fn parameter(&self) -> &str {
        &self.parameter
    }
}

impl fmt::Display for ExposureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid exposure parameter {}: {}",
            self.parameter, self.message
        )
    }
}

impl std::error::Error for ExposureError {}

fn validate_number(number: ExposureStageNumber, value: f32) -> Result<f32, ExposureError> {
    if !value.is_finite() {
        return Err(ExposureError::number(number, "value must be finite"));
    }
    // Endpoint comparison is inclusive and intentionally exact: authored
    // values are f32 and the bounds are exactly representable.
    if value < number.min() || value > number.max() {
        return Err(ExposureError::number(
            number,
            "value is outside its hard range",
        ));
    }
    // Canonicalize authored negative zero to positive zero without changing
    // any other value.
    Ok(if value == 0.0 { 0.0 } else { value })
}

fn validate_stage_value(
    exposure: f32,
    offset: f32,
    gamma: f32,
    numbers: [ExposureStageNumber; 3],
) -> Result<(f32, f32, f32), ExposureError> {
    Ok((
        validate_number(numbers[0], exposure)?,
        validate_number(numbers[1], offset)?,
        validate_number(numbers[2], gamma)?,
    ))
}

const MASTER_NUMBERS: [ExposureStageNumber; 3] = [
    ExposureStageNumber::MasterExposure,
    ExposureStageNumber::MasterOffset,
    ExposureStageNumber::MasterGamma,
];
const RED_NUMBERS: [ExposureStageNumber; 3] = [
    ExposureStageNumber::RedExposure,
    ExposureStageNumber::RedOffset,
    ExposureStageNumber::RedGamma,
];
const GREEN_NUMBERS: [ExposureStageNumber; 3] = [
    ExposureStageNumber::GreenExposure,
    ExposureStageNumber::GreenOffset,
    ExposureStageNumber::GreenGamma,
];
const BLUE_NUMBERS: [ExposureStageNumber; 3] = [
    ExposureStageNumber::BlueExposure,
    ExposureStageNumber::BlueOffset,
    ExposureStageNumber::BlueGamma,
];

/// One validated exposure / offset / gamma stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureStage {
    exposure_stops: f32,
    offset: f32,
    gamma: f32,
}

impl ExposureStage {
    /// Validate one stage. Non-finite, out-of-range and zero/negative gamma
    /// values are rejected without snapping or clamping.
    pub fn new(exposure_stops: f32, offset: f32, gamma: f32) -> Result<Self, ExposureError> {
        // The generic constructor has no channel group, so use neutral
        // parameter names for its diagnostics.
        let validate = |name: &'static str, value: f32, min: f32, max: f32| {
            if !value.is_finite() {
                return Err(ExposureError::new(name, "value must be finite"));
            }
            if value < min || value > max {
                return Err(ExposureError::new(name, "value is outside its hard range"));
            }
            Ok(if value == 0.0 { 0.0 } else { value })
        };
        let exposure_stops = validate(
            "exposure",
            exposure_stops,
            EXPOSURE_STOPS_MIN,
            EXPOSURE_STOPS_MAX,
        )?;
        let offset = validate("offset", offset, EXPOSURE_OFFSET_MIN, EXPOSURE_OFFSET_MAX)?;
        let gamma = validate("gamma", gamma, EXPOSURE_GAMMA_MIN, EXPOSURE_GAMMA_MAX)?;
        Ok(Self { exposure_stops, offset, gamma })
    }

    /// Validate the stop, offset and gamma triple against its stage-specific descriptors.
    pub fn from_numbers(
        exposure_stops: f32,
        offset: f32,
        gamma: f32,
        numbers: [ExposureStageNumber; 3],
    ) -> Result<Self, ExposureError> {
        let (exposure_stops, offset, gamma) =
            validate_stage_value(exposure_stops, offset, gamma, numbers)?;
        Ok(Self { exposure_stops, offset, gamma })
    }

    /// Exposure adjustment measured in stops.
    pub const fn exposure_stops(self) -> f32 {
        self.exposure_stops
    }

    /// Additive offset for this stage.
    pub const fn offset(self) -> f32 {
        self.offset
    }

    /// Positive gamma control applied by this stage.
    pub const fn gamma(self) -> f32 {
        self.gamma
    }

    /// Exact neutrality test (the neutral values are exact binary floats).
    pub fn is_neutral(self) -> bool {
        self.exposure_stops == 0.0 && self.offset == 0.0 && self.gamma == 1.0
    }

    /// Apply this stage to one scalar using signed-mirror gamma.
    #[inline]
    pub fn apply(self, value: f32) -> f32 {
        if self.is_neutral() {
            return value;
        }
        let raised = self.exposure_stops.exp2() * value + self.offset;
        if self.gamma == 1.0 {
            return raised;
        }
        exposure_signed_power(raised, self.gamma)
    }
}

/// Signed mirror power `sign(v) * |v|^(1/g)`, with positive zero at zero.
#[inline]
pub fn exposure_signed_power(value: f32, gamma: f32) -> f32 {
    if value == 0.0 {
        return 0.0;
    }
    let magnitude = value.abs().powf(1.0 / gamma);
    if value > 0.0 {
        magnitude
    } else {
        -magnitude
    }
}

/// Clamp a bypass-path scalar to the finite f32 interval.
#[inline]
pub fn exposure_saturate(value: f32) -> f32 {
    value.clamp(-EXPOSURE_F32_MAX, EXPOSURE_F32_MAX)
}

/// Odd-symmetric extended piecewise-sRGB scene-linear to encoded transfer.
#[inline]
pub fn exposure_srgb_encode_odd(value: f32) -> f32 {
    let magnitude = value.abs();
    if magnitude == 0.0 {
        return 0.0;
    }
    let encoded = if magnitude <= 0.0031308_f32 {
        12.92_f32 * magnitude
    } else {
        1.055_f32 * magnitude.powf(1.0 / 2.4_f32) - 0.055_f32
    };
    if value > 0.0 {
        encoded
    } else {
        -encoded
    }
}

/// Odd-symmetric extended piecewise-sRGB encoded to scene-linear transfer.
#[inline]
pub fn exposure_srgb_decode_odd(encoded: f32) -> f32 {
    let magnitude = encoded.abs();
    if magnitude == 0.0 {
        return 0.0;
    }
    let linear = if magnitude <= 0.04045_f32 {
        magnitude / 12.92_f32
    } else {
        ((magnitude + 0.055_f32) / 1.055_f32).powf(2.4_f32)
    };
    if encoded > 0.0 {
        linear
    } else {
        -linear
    }
}

/// GPU uniform slots for one validated exposure grade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureGpuControls {
    /// 0 = master, 1 = individual channels.
    pub channel_code: u32,
    /// 0 = direct linear, 1 = Mondrian extended-sRGB bypass path.
    pub bypass_flag: u32,
    pub master: [f32; 3],
    pub red: [f32; 3],
    pub green: [f32; 3],
    pub blue: [f32; 3],
}

/// A fully validated exposure v2 grade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureGrade {
    channels: ExposureChannels,
    master: ExposureStage,
    red: ExposureStage,
    green: ExposureStage,
    blue: ExposureStage,
    bypass_linear_light: bool,
}

impl ExposureGrade {
    /// Construct a validated grade. The stages are already validated by their
    /// constructors; this remains fallible so callers cannot skip a
    /// validation boundary by relying on a different constructor.
    pub fn new(
        channels: ExposureChannels,
        master: ExposureStage,
        red: ExposureStage,
        green: ExposureStage,
        blue: ExposureStage,
        bypass_linear_light: bool,
    ) -> Result<Self, ExposureError> {
        // Revalidate through the number-aware constructor. This catches stages
        // created through future unchecked internals too.
        let master = ExposureStage::from_numbers(
            master.exposure_stops,
            master.offset,
            master.gamma,
            MASTER_NUMBERS,
        )?;
        let red =
            ExposureStage::from_numbers(red.exposure_stops, red.offset, red.gamma, RED_NUMBERS)?;
        let green = ExposureStage::from_numbers(
            green.exposure_stops,
            green.offset,
            green.gamma,
            GREEN_NUMBERS,
        )?;
        let blue = ExposureStage::from_numbers(
            blue.exposure_stops,
            blue.offset,
            blue.gamma,
            BLUE_NUMBERS,
        )?;
        Ok(Self {
            channels,
            master,
            red,
            green,
            blue,
            bypass_linear_light,
        })
    }

    /// Select the master or individual RGB controls for evaluation.
    pub const fn channels(self) -> ExposureChannels {
        self.channels
    }

    /// Common exposure stage for all three channels.
    pub const fn master(self) -> ExposureStage {
        self.master
    }

    /// Independent stage for the red component.
    pub const fn red(self) -> ExposureStage {
        self.red
    }

    /// Independent stage for the green component.
    pub const fn green(self) -> ExposureStage {
        self.green
    }

    /// Independent stage for the blue component.
    pub const fn blue(self) -> ExposureStage {
        self.blue
    }

    /// Whether to bypass the linear-light processing route.
    pub const fn bypass_linear_light(self) -> bool {
        self.bypass_linear_light
    }

    /// True when the effective stages are neutral for either bypass value.
    pub fn is_identity(self) -> bool {
        match self.channels {
            ExposureChannels::Master => self.master.is_neutral(),
            ExposureChannels::IndividualChannels => {
                self.master.is_neutral()
                    && self.red.is_neutral()
                    && self.green.is_neutral()
                    && self.blue.is_neutral()
            }
        }
    }

    #[inline]
    fn apply_stages(self, rgb: [f32; 3]) -> [f32; 3] {
        let [r, g, b] = rgb;
        let [r, g, b] = [
            self.master.apply(r),
            self.master.apply(g),
            self.master.apply(b),
        ];
        if self.channels == ExposureChannels::IndividualChannels {
            [self.red.apply(r), self.green.apply(g), self.blue.apply(b)]
        } else {
            [r, g, b]
        }
    }

    /// Apply the direct scene-linear path (bypass flag ignored).
    #[inline]
    pub fn apply_direct_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        self.apply_stages(rgb)
    }

    /// Apply the Mondrian-defined extended piecewise-sRGB encoded-domain path.
    #[inline]
    pub fn apply_srgb_encoded_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        let encoded = [
            exposure_srgb_encode_odd(rgb[0]),
            exposure_srgb_encode_odd(rgb[1]),
            exposure_srgb_encode_odd(rgb[2]),
        ];
        let staged = self.apply_stages(encoded);
        let staged = [
            exposure_saturate(staged[0]),
            exposure_saturate(staged[1]),
            exposure_saturate(staged[2]),
        ];
        let linear = [
            exposure_srgb_decode_odd(staged[0]),
            exposure_srgb_decode_odd(staged[1]),
            exposure_srgb_decode_odd(staged[2]),
        ];
        [
            exposure_saturate(linear[0]),
            exposure_saturate(linear[1]),
            exposure_saturate(linear[2]),
        ]
    }

    /// Apply the path selected by the validated bypass flag.
    #[inline]
    pub fn apply_rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        if self.is_identity() {
            return rgb;
        }
        if self.bypass_linear_light {
            self.apply_srgb_encoded_rgb(rgb)
        } else {
            self.apply_direct_rgb(rgb)
        }
    }

    /// Apply one straight-alpha pixel. Non-positive alpha is skipped before
    /// either transfer and the returned alpha is copied bit-for-bit.
    #[inline]
    pub fn apply_pixel(self, pixel: [f32; 4]) -> [f32; 4] {
        if !has_positive_coverage(pixel[3]) {
            return pixel;
        }
        let rgb = self.apply_rgb([pixel[0], pixel[1], pixel[2]]);
        [rgb[0], rgb[1], rgb[2], pixel[3]]
    }

    /// The exact uniform slots consumed by the renderer packer.
    pub fn gpu_controls(self) -> ExposureGpuControls {
        let stage = |stage: ExposureStage| [stage.exposure_stops, stage.offset, stage.gamma];
        ExposureGpuControls {
            channel_code: match self.channels {
                ExposureChannels::Master => 0,
                ExposureChannels::IndividualChannels => 1,
            },
            bypass_flag: u32::from(self.bypass_linear_light),
            master: stage(self.master),
            red: stage(self.red),
            green: stage(self.green),
            blue: stage(self.blue),
        }
    }
}

/// Number of pixels between cancellation checkpoints for the exposure kernel.
const EXPOSURE_KERNEL_CHUNK: usize = 4_096;

/// Checkpointed straight-alpha Float32 exposure kernel.
pub fn apply_exposure_grade_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: ExposureGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    for chunk in pixels.chunks_mut(EXPOSURE_KERNEL_CHUNK) {
        checkpoint()?;
        for pixel in chunk {
            if !has_positive_coverage(pixel[3]) {
                continue;
            }
            let rgb = grade.apply_rgb([pixel[0], pixel[1], pixel[2]]);
            pixel[0] = rgb[0];
            pixel[1] = rgb[1];
            pixel[2] = rgb[2];
        }
    }
    checkpoint()
}

/// Structural v2 sentinel test. This checks property *presence* only.
pub fn basic_correction_uses_exposure_dialect(effect: &EffectNode) -> bool {
    effect.effect_type == EffectType::BasicCorrection
        && effect.properties.iter().any(|(_, property)| {
            property.descriptor.parameter_id() == &builtin_parameter_id(EXPOSURE_CHANNELS_PARAMETER)
        })
}

fn has_any_exposure_v2_parameter(effect: &EffectNode) -> Option<&'static str> {
    for parameter in EXPOSURE_V2_PARAMETER_IDS {
        let id = builtin_parameter_id(parameter);
        if effect
            .properties
            .iter()
            .any(|(_, property)| property.descriptor.parameter_id() == &id)
        {
            return Some(parameter);
        }
    }
    None
}

fn v2_value(
    effect: &EffectNode,
    time: TimelineTime,
    parameter: &str,
) -> Result<Option<PropertyValue>, ExposureError> {
    let id = builtin_parameter_id(parameter);
    if !effect
        .properties
        .iter()
        .any(|(_, property)| property.descriptor.parameter_id() == &id)
    {
        return Ok(None);
    }
    effect
        .evaluate_parameter(&id, time)
        .map(Some)
        .ok_or_else(|| ExposureError::new(parameter, "present property could not be evaluated"))
}

fn v2_number(
    effect: &EffectNode,
    time: TimelineTime,
    number: ExposureStageNumber,
) -> Result<f32, ExposureError> {
    match v2_value(effect, time, number.parameter_name())? {
        None => Ok(number.neutral()),
        Some(PropertyValue::Float(value)) => validate_number(number, value),
        Some(_) => Err(ExposureError::number(
            number,
            "expected a Float property value",
        )),
    }
}

fn v2_stage(
    effect: &EffectNode,
    time: TimelineTime,
    numbers: [ExposureStageNumber; 3],
) -> Result<ExposureStage, ExposureError> {
    ExposureStage::from_numbers(
        v2_number(effect, time, numbers[0])?,
        v2_number(effect, time, numbers[1])?,
        v2_number(effect, time, numbers[2])?,
        numbers,
    )
}

fn v2_channels(effect: &EffectNode, time: TimelineTime) -> Result<ExposureChannels, ExposureError> {
    match v2_value(effect, time, EXPOSURE_CHANNELS_PARAMETER)? {
        None => Ok(ExposureChannels::Master),
        Some(PropertyValue::Enum(key)) => ExposureChannels::from_key(&key),
        Some(_) => Err(ExposureError::new(
            EXPOSURE_CHANNELS_PARAMETER,
            "expected an Enum property value",
        )),
    }
}

fn v2_bypass(effect: &EffectNode, time: TimelineTime) -> Result<bool, ExposureError> {
    match v2_value(effect, time, "bypass_linear_light")? {
        None => Ok(false),
        Some(PropertyValue::Bool(value)) => Ok(value),
        Some(_) => Err(ExposureError::new(
            "bypass_linear_light",
            "expected a Bool property value",
        )),
    }
}

/// Outcome of the structural dialect check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicCorrectionDialect {
    /// No v2 properties are present: evaluate through the legacy color grade.
    Legacy,
    /// The sentinel is present: evaluate (and validate) the exposure dialect.
    Exposure,
}

/// Classify a Basic Correction node by property presence. A new non-sentinel
/// property without the sentinel is a malformed partial v2 node and errors.
pub fn basic_correction_dialect(
    effect: &EffectNode,
) -> Result<BasicCorrectionDialect, ExposureError> {
    if basic_correction_uses_exposure_dialect(effect) {
        return Ok(BasicCorrectionDialect::Exposure);
    }
    if let Some(parameter) = has_any_exposure_v2_parameter(effect) {
        return Err(ExposureError::new(
            parameter,
            "exposure v2 property is present without the exposure_channels sentinel",
        ));
    }
    Ok(BasicCorrectionDialect::Legacy)
}

/// Evaluate and validate the v2 exposure dialect from a node.
///
/// Returns `Ok(None)` for an unmarked legacy node. A malformed partial v2
/// node, or any invalid sentinel/value, returns a parameter-specific error;
/// it never falls back to legacy evaluation.
pub fn exposure_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<Option<ExposureGrade>, ExposureError> {
    match basic_correction_dialect(effect)? {
        BasicCorrectionDialect::Legacy => Ok(None),
        BasicCorrectionDialect::Exposure => Ok(Some(exposure_grade_from_v2_node(effect, time)?)),
    }
}

/// Evaluate and validate a node that must carry the v2 sentinel.
pub fn exposure_grade_from_v2_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<ExposureGrade, ExposureError> {
    if !basic_correction_uses_exposure_dialect(effect) {
        return Err(ExposureError::new(
            EXPOSURE_CHANNELS_PARAMETER,
            "exposure v2 requires the exposure_channels sentinel",
        ));
    }
    let channels = v2_channels(effect, time)?;
    let master = v2_stage(effect, time, MASTER_NUMBERS)?;
    let red = v2_stage(effect, time, RED_NUMBERS)?;
    let green = v2_stage(effect, time, GREEN_NUMBERS)?;
    let blue = v2_stage(effect, time, BLUE_NUMBERS)?;
    let bypass_linear_light = v2_bypass(effect, time)?;
    ExposureGrade::new(channels, master, red, green, blue, bypass_linear_light)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(exposure: f32, offset: f32, gamma: f32) -> ExposureStage {
        ExposureStage::new(exposure, offset, gamma).expect("valid stage")
    }

    fn grade(bypass: bool) -> ExposureGrade {
        ExposureGrade::new(
            ExposureChannels::Master,
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            bypass,
        )
        .expect("valid grade")
    }

    #[test]
    fn stops_are_base_two_and_not_clipped() {
        let positive = stage(1.0, 0.0, 1.0);
        let negative = stage(-1.0, 0.0, 1.0);
        assert_eq!(positive.apply(1.0), 2.0);
        assert_eq!(negative.apply(1.0), 0.5);
        assert_eq!(stage(0.0, 0.0, 1.0).apply(0.37), 0.37);
        assert_eq!(stage(1.0, 0.0, 1.0).apply(-0.5), -1.0);
    }

    #[test]
    fn offset_and_signed_mirror_gamma_follow_the_formula() {
        assert_eq!(stage(1.0, 0.25, 1.0).apply(1.0), 2.25);
        assert_eq!(stage(0.0, 0.25, 2.0).apply(1.0), 1.25_f32.sqrt());
        assert_eq!(stage(0.0, 0.25, 2.0).apply(-1.0), -0.75_f32.sqrt());
        assert_eq!(stage(0.0, -2.0, 1.0).apply(-1.0), -3.0);
        assert_eq!(stage(0.0, 0.0, 2.0).apply(0.0), 0.0);
        assert_eq!(stage(2.0, 0.0, 1.0).apply(3.0), 12.0);
    }

    #[test]
    fn channel_order_is_master_then_individual_only() {
        let master = stage(1.0, 0.25, 2.0);
        let red = stage(-1.0, 0.0, 1.0);
        let neutral = stage(0.0, 0.0, 1.0);
        let individual = ExposureGrade::new(
            ExposureChannels::IndividualChannels,
            master,
            red,
            neutral,
            neutral,
            false,
        )
        .unwrap();
        assert_eq!(
            individual.apply_direct_rgb([1.0, 1.0, 1.0]),
            [0.75, 1.5, 1.5]
        );
        let master_only = ExposureGrade::new(
            ExposureChannels::Master,
            master,
            red,
            neutral,
            neutral,
            false,
        )
        .unwrap();
        assert_eq!(
            master_only.apply_direct_rgb([1.0, 1.0, 1.0]),
            [1.5, 1.5, 1.5]
        );
        assert!(!master_only.is_identity());
    }

    #[test]
    fn identity_uses_only_the_effective_stages_and_both_bypass_values() {
        let neutral = stage(0.0, 0.0, 1.0);
        let red = stage(1.0, 0.0, 1.0);
        for bypass in [false, true] {
            let master = ExposureGrade::new(
                ExposureChannels::Master,
                neutral,
                red,
                neutral,
                neutral,
                bypass,
            )
            .unwrap();
            assert!(master.is_identity());
            assert_eq!(master.apply_rgb([0.18, -0.2, 2.0]), [0.18, -0.2, 2.0]);
            let individual = ExposureGrade::new(
                ExposureChannels::IndividualChannels,
                neutral,
                red,
                neutral,
                neutral,
                bypass,
            )
            .unwrap();
            assert!(!individual.is_identity());
        }
    }

    #[test]
    fn stage_validation_rejects_nonfinite_range_and_nonpositive_gamma() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 100.01, -100.01] {
            assert!(ExposureStage::new(bad, 0.0, 1.0).is_err());
        }
        for bad in [f32::NAN, 2.01, -2.01] {
            assert!(ExposureStage::new(0.0, bad, 1.0).is_err());
        }
        for bad in [f32::NAN, 0.0, -0.1, 0.0999, 10.001, f32::INFINITY] {
            assert!(ExposureStage::new(0.0, 0.0, bad).is_err());
        }
        assert!(ExposureStage::new(-100.0, -2.0, 0.1).is_ok());
        assert!(ExposureStage::new(100.0, 2.0, 10.0).is_ok());
        let canonical = ExposureStage::new(-0.0, -0.0, 1.0).unwrap();
        assert!(canonical.exposure_stops().is_sign_positive());
        assert!(canonical.offset().is_sign_positive());
    }

    #[test]
    fn srgb_transfer_is_standard_inside_unit_and_odd_extended() {
        assert_eq!(exposure_srgb_encode_odd(0.0), 0.0);
        assert_eq!(exposure_srgb_encode_odd(-0.0), 0.0);
        let encoded = exposure_srgb_encode_odd(0.18);
        assert!((encoded - 0.46135616).abs() < 2e-6);
        let decoded = exposure_srgb_decode_odd(encoded);
        assert!((decoded - 0.18).abs() < 2e-6);
        assert!((exposure_srgb_encode_odd(0.0031308_f32) - 0.0031308_f32 * 12.92).abs() < 1e-8);
        assert_eq!(
            exposure_srgb_encode_odd(-0.18),
            -exposure_srgb_encode_odd(0.18)
        );
        assert_eq!(
            exposure_srgb_decode_odd(-encoded),
            -exposure_srgb_decode_odd(encoded)
        );
        assert!(exposure_srgb_encode_odd(4.0) > 1.0);
        assert!(exposure_srgb_encode_odd(0.001) > 0.0);
    }

    #[test]
    fn bypass_runs_stages_on_encoded_values_and_saturates_finite() {
        let direct = ExposureGrade::new(
            ExposureChannels::Master,
            stage(1.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            false,
        )
        .unwrap();
        let mut bypass = direct;
        bypass.bypass_linear_light = true;
        assert!((direct.apply_rgb([0.18; 3])[0] - 0.36).abs() < 1e-7);
        assert!((bypass.apply_rgb([0.18; 3])[0] - 0.8331).abs() < 2e-4);
        assert_ne!(direct.apply_rgb([0.18; 3]), bypass.apply_rgb([0.18; 3]));
        // Overflow on the encoded stage clamps to the finite positive maximum,
        // then the decode overflow clamps again rather than emitting infinity.
        let extreme = ExposureGrade::new(
            ExposureChannels::Master,
            stage(100.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            true,
        )
        .unwrap();
        let out = extreme.apply_rgb([f32::MAX, -f32::MAX, 0.0]);
        assert!(out.iter().all(|value| value.is_finite()));
        assert_eq!(out[0], f32::MAX);
        assert_eq!(out[1], -f32::MAX);
        assert_eq!(out[2], 0.0);
        // Negative and tiny inputs use the mirrored branches without NaN.
        assert!(extreme.apply_rgb([-1e-20, 1e-20, 1.0]).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn direct_extreme_values_are_not_saturated() {
        let extreme = ExposureGrade::new(
            ExposureChannels::Master,
            stage(100.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            false,
        )
        .unwrap();
        assert_eq!(
            extreme.apply_rgb([f32::MAX, -f32::MAX, 1.0])[0],
            f32::INFINITY
        );
        assert_eq!(
            extreme.apply_rgb([f32::MAX, -f32::MAX, 1.0])[1],
            f32::NEG_INFINITY
        );
    }

    #[test]
    fn pixel_alpha_gate_preserves_zero_hidden_and_oob_alpha() {
        let grade = ExposureGrade::new(
            ExposureChannels::Master,
            stage(1.0, 0.1, 2.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            true,
        )
        .unwrap();
        for alpha in [0.0, -0.0, -1.0] {
            let input = [0.3, 0.4, 0.5, alpha];
            assert_eq!(pixel_bits(grade.apply_pixel(input)), pixel_bits(input));
        }
        let partial = grade.apply_pixel([0.18, -0.18, 0.01, 0.25]);
        assert_eq!(partial[3], 0.25);
        assert_eq!(partial[3].to_bits(), 0.25_f32.to_bits());
        let oob = grade.apply_pixel([1.0, 1.0, 1.0, 2.5]);
        assert_eq!(oob[3], 2.5);
    }

    #[test]
    fn slice_kernel_checkpoints_chunks_and_skips_hidden_pixels() {
        let grade = ExposureGrade::new(
            ExposureChannels::Master,
            stage(1.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            stage(0.0, 0.0, 1.0),
            false,
        )
        .unwrap();
        let hidden = [0.125, 0.25, 0.5, 0.0];
        let visible = [0.125, 0.25, 0.5, 0.75];
        let mut pixels = vec![hidden; 4_096];
        pixels.push(visible);
        pixels.push(hidden);
        let mut checks = 0usize;
        let result: Result<(), ()> =
            apply_exposure_grade_rgba_f32_controlled(&mut pixels, grade, &mut || {
                checks += 1;
                Ok(())
            });
        assert!(result.is_ok());
        assert_eq!(checks, 3); // 2 chunks plus the terminal checkpoint
        assert_eq!(pixel_bits(pixels[0]), pixel_bits(hidden));
        assert_eq!(pixels[4_096], [0.25, 0.5, 1.0, 0.75]);
        assert_eq!(pixel_bits(pixels[4_097]), pixel_bits(hidden));
        struct Cancel;
        let mut cancel_checks = 0;
        let mut pixels = vec![visible; 4_097];
        let result: Result<(), Cancel> =
            apply_exposure_grade_rgba_f32_controlled(&mut pixels, grade, &mut || {
                cancel_checks += 1;
                if cancel_checks == 2 {
                    Err(Cancel)
                } else {
                    Ok(())
                }
            });
        assert!(matches!(result, Err(Cancel)));
        assert_eq!(pixels[4_096], visible);
    }

    #[test]
    fn gpu_controls_use_reserved_kind_layout_and_exact_bits() {
        let individual = ExposureGrade::new(
            ExposureChannels::IndividualChannels,
            stage(1.0, 0.25, 2.0),
            stage(-1.0, 0.5, 3.0),
            stage(2.0, -0.5, 4.0),
            stage(0.0, 0.0, 1.0),
            true,
        )
        .unwrap();
        let controls = individual.gpu_controls();
        assert_eq!(controls.channel_code, 1);
        assert_eq!(controls.bypass_flag, 1);
        assert_eq!(controls.master, [1.0, 0.25, 2.0]);
        assert_eq!(controls.red, [-1.0, 0.5, 3.0]);
        assert_eq!(controls.green, [2.0, -0.5, 4.0]);
        assert_eq!(controls.blue, [0.0, 0.0, 1.0]);
        let neutral = grade(false);
        assert_eq!(neutral.gpu_controls().channel_code, 0);
        assert_eq!(neutral.gpu_controls().bypass_flag, 0);
    }

    fn pixel_bits(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }
}
