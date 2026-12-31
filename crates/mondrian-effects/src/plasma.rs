//! Full-frame procedural plasma in straight RGBA. Four radial fields feed
//! a common oscillator with independent colour and coverage phases.
//! The CPU evaluates in f64. The GPU shares the projected geometry, with
//! separate integer and fractional distance terms for long, narrow grids.
//! The owner resolves phase automation and a signed timeline oscillator
//! once per graph. Neither backend receives a frame counter or wall time.

mod gpu;
pub use gpu::PlasmaGpuControls;

use crate::generator_aperture::{CoveredAxis, ProjectedAperture};
use crate::{EffectFrameExtent, EffectRasterBounds, GeneratorAperture};
use mondrian_core::ImageSampling;
use std::convert::Infallible;
use std::hash::{Hash, Hasher};

/// Default alpha phase in turns.
pub const PLASMA_DEFAULT_ALPHA_PHASE: f64 = 0.4375;
/// Default global phase in turns.
pub const PLASMA_DEFAULT_PHASE: f64 = 0.0;
/// One slow turn in eight seconds. Zero freezes the clock, leaving phase automation active.
pub const PLASMA_DEFAULT_PHASE_SPEED: f64 = 0.125;
/// Absolute authoring limit in turns per second, in either direction.
pub const PLASMA_PHASE_SPEED_LIMIT: f64 = 8.0;
/// Default red phase in turns.
pub const PLASMA_DEFAULT_RED_PHASE: f64 = 0.0625;
/// Default green phase in turns.
pub const PLASMA_DEFAULT_GREEN_PHASE: f64 = 0.1875;
/// Default blue phase in turns.
pub const PLASMA_DEFAULT_BLUE_PHASE: f64 = 0.3125;
/// Default first circle center, in normalized canvas coordinates.
pub const PLASMA_DEFAULT_CIRCLE_1_CENTER: [f64; 3] = [0.33, 0.67, 0.0];
/// Default second circle center, in normalized canvas coordinates.
pub const PLASMA_DEFAULT_CIRCLE_2_CENTER: [f64; 3] = [0.67, 0.67, 0.0];
/// Default third circle center, in normalized canvas coordinates.
pub const PLASMA_DEFAULT_CIRCLE_3_CENTER: [f64; 3] = [0.67, 0.33, 0.0];
/// Default fourth circle center, in normalized canvas coordinates.
pub const PLASMA_DEFAULT_CIRCLE_4_CENTER: [f64; 3] = [0.33, 0.33, 0.0];
/// Default field weight for each of the four circles.
pub const PLASMA_DEFAULT_CIRCLE_WEIGHT: f64 = 1.0;
/// Default per-circle radius scale for each of the four circles.
pub const PLASMA_DEFAULT_CIRCLE_SCALE: f64 = 1.0;
/// Default first circle profile code (Rings).
pub const PLASMA_DEFAULT_CIRCLE_1_TYPE: u8 = 1;
/// Default second circle profile code (Bands).
pub const PLASMA_DEFAULT_CIRCLE_2_TYPE: u8 = 2;
/// Default third circle profile code (Bands).
pub const PLASMA_DEFAULT_CIRCLE_3_TYPE: u8 = 2;
/// Default fourth circle profile code (Bands).
pub const PLASMA_DEFAULT_CIRCLE_4_TYPE: u8 = 2;
/// Default global radius scale.
pub const PLASMA_DEFAULT_SCALE: f64 = 1.0;
/// Default echo depth (no echo).
pub const PLASMA_DEFAULT_DEPTH: i64 = 0;
/// Default combining operation code (Average).
pub const PLASMA_DEFAULT_OPERATION: u8 = 0;

/// Lowest accepted field weight.
pub const PLASMA_MIN_CIRCLE_WEIGHT: f64 = 0.0;
/// Highest accepted field weight.
pub const PLASMA_MAX_CIRCLE_WEIGHT: f64 = 1.0;
/// Lowest accepted global or per-circle radius scale.
pub const PLASMA_MIN_SCALE: f64 = 0.05;
/// Highest accepted global or per-circle radius scale.
pub const PLASMA_MAX_SCALE: f64 = 8.0;
/// Lowest accepted circle center x/y component.
pub const PLASMA_MIN_CENTER: f64 = -2.0;
/// Highest accepted circle center x/y component.
pub const PLASMA_MAX_CENTER: f64 = 2.0;
/// Lowest accepted echo depth.
pub const PLASMA_MIN_DEPTH: i64 = 0;
/// Highest accepted echo depth.
pub const PLASMA_MAX_DEPTH: i64 = 4;
/// Processed-pixel interval between cooperative cancellation checkpoints.
pub const PLASMA_CHECKPOINT_STRIDE: usize = 4096;

/// One bilingual enum option label for a Plasma control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlasmaOption {
    /// The stable numeric-spelling schema key and identity.
    pub key: &'static str,
    /// Chinese label shown in localized UI/schema metadata.
    pub zh: &'static str,
    /// English label shown in localized UI/schema metadata.
    pub en: &'static str,
}

/// Circle profile options in authoritative key order.
pub const PLASMA_CIRCLE_TYPE_OPTIONS: [PlasmaOption; 4] = [
    PlasmaOption { key: "1", zh: "圆环", en: "Rings" },
    PlasmaOption { key: "2", zh: "条带", en: "Bands" },
    PlasmaOption { key: "3", zh: "核心", en: "Core" },
    PlasmaOption { key: "4", zh: "波纹", en: "Ripple" },
];

/// Scalar combining-operation options in authoritative key order.
pub const PLASMA_OPERATION_OPTIONS: [PlasmaOption; 5] = [
    PlasmaOption { key: "0", zh: "平均", en: "Average" },
    PlasmaOption { key: "1", zh: "最大值", en: "Maximum" },
    PlasmaOption { key: "2", zh: "最小值", en: "Minimum" },
    PlasmaOption { key: "3", zh: "极差", en: "Range" },
    PlasmaOption { key: "4", zh: "乘积", en: "Product" },
];

/// A validated circle profile selector (keys `1`..`4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PlasmaCircleType {
    /// Concentric cosine rings.
    Rings = 1,
    /// Periodic triangular bands.
    Bands = 2,
    /// Gaussian central core.
    Core = 3,
    /// Rational radial ripple.
    Ripple = 4,
}

impl PlasmaCircleType {
    /// Resolves a validated numeric option code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Rings),
            2 => Some(Self::Bands),
            3 => Some(Self::Core),
            4 => Some(Self::Ripple),
            _ => None,
        }
    }

    /// Resolves an exact ASCII schema key; no trimming or case folding occurs.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "1" => Some(Self::Rings),
            "2" => Some(Self::Bands),
            "3" => Some(Self::Core),
            "4" => Some(Self::Ripple),
            _ => None,
        }
    }

    /// The numeric option code used by the grade identity.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable numeric-spelling schema key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Rings => "1",
            Self::Bands => "2",
            Self::Core => "3",
            Self::Ripple => "4",
        }
    }
}

/// A validated scalar combining operation (keys `0`..`4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PlasmaOperation {
    /// Arithmetic mean of the four weighted fields.
    Average = 0,
    /// Largest weighted field.
    Maximum = 1,
    /// Smallest weighted field.
    Minimum = 2,
    /// Maximum minus minimum weighted field.
    Range = 3,
    /// Product of the four weighted fields.
    Product = 4,
}

impl PlasmaOperation {
    /// Resolves a validated numeric option code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Average),
            1 => Some(Self::Maximum),
            2 => Some(Self::Minimum),
            3 => Some(Self::Range),
            4 => Some(Self::Product),
            _ => None,
        }
    }

    /// Resolves an exact ASCII schema key; no trimming or case folding occurs.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "0" => Some(Self::Average),
            "1" => Some(Self::Maximum),
            "2" => Some(Self::Minimum),
            "3" => Some(Self::Range),
            "4" => Some(Self::Product),
            _ => None,
        }
    }

    /// The numeric option code used by the grade identity.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable numeric-spelling schema key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Average => "0",
            Self::Maximum => "1",
            Self::Minimum => "2",
            Self::Range => "3",
            Self::Product => "4",
        }
    }
}

/// Failure of the validated Plasma grade or CPU kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlasmaError {
    /// An authored scalar or center component is NaN or infinite.
    #[error("plasma {0} must be finite")]
    NonFinite(&'static str),
    /// An authored scalar or center x/y is outside its inclusive domain.
    #[error("plasma {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// A circle center's unused z slot is not exactly zero.
    #[error("plasma {0} z component must be zero")]
    InvalidCenterZ(&'static str),
    /// A numeric enum code is not offered by the schema.
    #[error("plasma {field} code {code} is not offered by the schema")]
    InvalidOption {
        /// The rejected parameter field.
        field: &'static str,
        /// The rejected numeric code.
        code: u8,
    },
    /// A pixel slice does not have exactly `width * height` samples.
    #[error("plasma pixel buffer does not match the frame extent")]
    InvalidPixelBuffer,
    /// The frame extent does not fit the addressable pixel range.
    #[error("plasma frame extent overflows the addressable range")]
    ExtentOverflow,
    /// The fresh full-frame output buffer could not be allocated.
    #[error("plasma could not allocate its output buffer")]
    AllocationFailed,
    /// A defensive computation guard observed a non-finite result.
    #[error("plasma computation produced a non-finite value")]
    NonFiniteOutput,
}

/// Controls for one of the four Plasma circles, in the order used by the schema.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlasmaCircleParameters {
    /// Normalized [x, y, z] coordinates. The reserved z component must be zero.
    pub center: [f64; 3],
    /// Contribution of this circle, from zero to one.
    pub weight: f64,
    /// Radius multiplier before the global scale.
    pub scale: f64,
    /// Authored [`PlasmaCircleType`] code (1 through 4).
    pub profile: u8,
}

/// Plasma authoring values before phase normalization and menu decoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlasmaParameters {
    /// Alpha phase in turns.
    pub alpha_phase: f64,
    /// Shared phase in turns.
    pub phase: f64,
    /// Red phase in turns.
    pub red_phase: f64,
    /// Green phase in turns.
    pub green_phase: f64,
    /// Blue phase in turns.
    pub blue_phase: f64,
    /// Circle 1 through circle 4. Order affects identity even at zero weight.
    pub circles: [PlasmaCircleParameters; 4],
    /// Global radius multiplier.
    pub scale: f64,
    /// Echo depth in the inclusive range 0 to 4.
    pub depth: i64,
    /// Authored [`PlasmaOperation`] code (0 through 4).
    pub operation: u8,
    /// Fixed physical aperture or the host project canvas.
    pub aperture: Option<GeneratorAperture>,
}

impl Default for PlasmaParameters {
    fn default() -> Self {
        Self {
            alpha_phase: PLASMA_DEFAULT_ALPHA_PHASE,
            phase: PLASMA_DEFAULT_PHASE,
            red_phase: PLASMA_DEFAULT_RED_PHASE,
            green_phase: PLASMA_DEFAULT_GREEN_PHASE,
            blue_phase: PLASMA_DEFAULT_BLUE_PHASE,
            circles: [
                PlasmaCircleParameters {
                    center: PLASMA_DEFAULT_CIRCLE_1_CENTER,
                    weight: PLASMA_DEFAULT_CIRCLE_WEIGHT,
                    scale: PLASMA_DEFAULT_CIRCLE_SCALE,
                    profile: PLASMA_DEFAULT_CIRCLE_1_TYPE,
                },
                PlasmaCircleParameters {
                    center: PLASMA_DEFAULT_CIRCLE_2_CENTER,
                    weight: PLASMA_DEFAULT_CIRCLE_WEIGHT,
                    scale: PLASMA_DEFAULT_CIRCLE_SCALE,
                    profile: PLASMA_DEFAULT_CIRCLE_2_TYPE,
                },
                PlasmaCircleParameters {
                    center: PLASMA_DEFAULT_CIRCLE_3_CENTER,
                    weight: PLASMA_DEFAULT_CIRCLE_WEIGHT,
                    scale: PLASMA_DEFAULT_CIRCLE_SCALE,
                    profile: PLASMA_DEFAULT_CIRCLE_3_TYPE,
                },
                PlasmaCircleParameters {
                    center: PLASMA_DEFAULT_CIRCLE_4_CENTER,
                    weight: PLASMA_DEFAULT_CIRCLE_WEIGHT,
                    scale: PLASMA_DEFAULT_CIRCLE_SCALE,
                    profile: PLASMA_DEFAULT_CIRCLE_4_TYPE,
                },
            ],
            scale: PLASMA_DEFAULT_SCALE,
            depth: PLASMA_DEFAULT_DEPTH,
            operation: PLASMA_DEFAULT_OPERATION,
            aperture: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PlasmaCircle {
    center: [f64; 3],
    weight: f64,
    scale: f64,
    profile: PlasmaCircleType,
}

impl PlasmaCircle {
    fn validate(
        circle: PlasmaCircleParameters,
        [center, weight, scale, profile]: [&'static str; 4],
    ) -> Result<Self, PlasmaError> {
        Ok(Self {
            center: validate_center(circle.center, center)?,
            weight: validate_field(
                circle.weight,
                weight,
                PLASMA_MIN_CIRCLE_WEIGHT,
                PLASMA_MAX_CIRCLE_WEIGHT,
            )?,
            scale: validate_field(circle.scale, scale, PLASMA_MIN_SCALE, PLASMA_MAX_SCALE)?,
            profile: PlasmaCircleType::from_code(circle.profile)
                .ok_or(PlasmaError::InvalidOption { field: profile, code: circle.profile })?,
        })
    }
}

/// Canonical parameters of one `builtin.plasma` node.
///
/// Fields stay private so only a fully validated value can enter the kernel.
/// Validation never clamps authored state. Phases are canonicalized to the
/// non-negative f64 remainder in `[0, 1)` and negative zero is canonicalized
/// to positive zero for identity and hashing.
#[derive(Clone, Copy, Debug)]
pub struct PlasmaGrade {
    alpha_phase: f64,
    phase: f64,
    red_phase: f64,
    green_phase: f64,
    blue_phase: f64,
    circles: [PlasmaCircle; 4],
    scale: f64,
    depth: u8,
    operation: PlasmaOperation,
    aperture: Option<GeneratorAperture>,
}

fn canonical_zero(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn validate_finite(value: f64, field: &'static str) -> Result<f64, PlasmaError> {
    if !value.is_finite() {
        return Err(PlasmaError::NonFinite(field));
    }
    Ok(canonical_zero(value))
}

fn validate_field(value: f64, field: &'static str, min: f64, max: f64) -> Result<f64, PlasmaError> {
    let value = validate_finite(value, field)?;
    if !(min..=max).contains(&value) {
        return Err(PlasmaError::OutOfRange(field));
    }
    Ok(value)
}

fn validate_phase(value: f64, field: &'static str) -> Result<f64, PlasmaError> {
    let value = validate_finite(value, field)?;
    // x - floor(x) is the normative canonical remainder. For a tiny negative
    // input the subtraction can round up to exactly 1.0; folding that result
    // back to 0.0 keeps the stored phase inside [0, 1) and periodic.
    let remainder = value - value.floor();
    Ok(if remainder >= 1.0 {
        0.0
    } else {
        canonical_zero(remainder)
    })
}

/// Fraction of one turn at the exact signed author time. A finite double is
/// an integer significand divided by a power of two in our speed range.
/// An i64 time numerator times that 53-bit integer fits in u128. Discard
/// complete turns before converting to floating point, even past 2^53 s.
fn clock_turns(time: mondrian_core::TimelineTime, speed: f64) -> Result<f64, PlasmaError> {
    let speed = validate_field(
        speed,
        "phase_speed",
        -PLASMA_PHASE_SPEED_LIMIT,
        PLASMA_PHASE_SPEED_LIMIT,
    )?;
    if speed == 0. || time.is_zero() {
        return Ok(0.);
    }
    let bits = speed.abs().to_bits();
    let exponent = (bits >> 52) as u32;
    let implicit = 1_u64 << 52;
    let significand = (bits & (implicit - 1)) | if exponent == 0 { 0 } else { implicit };
    let shift = 1023 + 52 - exponent.max(1);
    let numerator = u128::from(time.numerator().unsigned_abs()) * u128::from(significand);
    let denominator = time.denominator() as u128;
    let reverse = time.is_negative() != speed.is_sign_negative();
    if shift > denominator.leading_zeros() {
        // The full denominator exceeds 128 bits and the numerator has at
        // most 116. Even subnormal speeds cannot complete one turn here.
        return Ok(time.to_f64() * speed);
    }
    let period = denominator << shift;
    let remainder = numerator % period;
    if remainder == period - remainder {
        return Ok(0.5);
    }
    // Represent the nearest signed fraction, preserving small negative
    // offsets instead of rounding them to a whole turn before composition.
    let (distance, negative) = if remainder > period / 2 {
        (period - remainder, !reverse)
    } else {
        (remainder, reverse)
    };
    let turns = distance as f64 / period as f64;
    Ok(if negative { -turns } else { turns })
}

fn validate_center(value: [f64; 3], field: &'static str) -> Result<[f64; 3], PlasmaError> {
    if value.iter().any(|component| !component.is_finite()) {
        return Err(PlasmaError::NonFinite(field));
    }
    let center = value.map(canonical_zero);
    if !(PLASMA_MIN_CENTER..=PLASMA_MAX_CENTER).contains(&center[0])
        || !(PLASMA_MIN_CENTER..=PLASMA_MAX_CENTER).contains(&center[1])
    {
        return Err(PlasmaError::OutOfRange(field));
    }
    if center[2] != 0.0 {
        return Err(PlasmaError::InvalidCenterZ(field));
    }
    Ok(center)
}

impl PlasmaGrade {
    /// Resolve a static rate in turns per second with the phase evaluated at
    /// this exact author time. The immutable grade stores only visible state,
    /// so repeated periods share an identity across seeks and both backends.
    pub fn at_time(
        parameters: PlasmaParameters,
        speed: f64,
        time: mondrian_core::TimelineTime,
    ) -> Result<Self, PlasmaError> {
        let mut grade = Self::new(parameters)?;
        grade.phase = validate_phase(grade.phase + clock_turns(time, speed)?, "phase")?;
        Ok(grade)
    }

    /// Validate every circle and phase in schema order, including inactive controls.
    ///
    /// # Errors
    ///
    /// Returns [`PlasmaError`] for the first invalid field without clamping.
    pub fn new(parameters: PlasmaParameters) -> Result<Self, PlasmaError> {
        let PlasmaParameters {
            alpha_phase,
            phase,
            red_phase,
            green_phase,
            blue_phase,
            circles,
            scale,
            depth,
            operation,
            aperture,
        } = parameters;
        let alpha_phase = validate_phase(alpha_phase, "alpha_phase")?;
        let phase = validate_phase(phase, "phase")?;
        let red_phase = validate_phase(red_phase, "red_phase")?;
        let green_phase = validate_phase(green_phase, "green_phase")?;
        let blue_phase = validate_phase(blue_phase, "blue_phase")?;
        let circles = [
            PlasmaCircle::validate(
                circles[0],
                [
                    "circle_1_center",
                    "circle_1",
                    "circle_1_scale",
                    "circle_1_type",
                ],
            )?,
            PlasmaCircle::validate(
                circles[1],
                [
                    "circle_2_center",
                    "circle_2",
                    "circle_2_scale",
                    "circle_2_type",
                ],
            )?,
            PlasmaCircle::validate(
                circles[2],
                [
                    "circle_3_center",
                    "circle_3",
                    "circle_3_scale",
                    "circle_3_type",
                ],
            )?,
            PlasmaCircle::validate(
                circles[3],
                [
                    "circle_4_center",
                    "circle_4",
                    "circle_4_scale",
                    "circle_4_type",
                ],
            )?,
        ];
        let scale = validate_field(scale, "scale", PLASMA_MIN_SCALE, PLASMA_MAX_SCALE)?;
        if !(PLASMA_MIN_DEPTH..=PLASMA_MAX_DEPTH).contains(&depth) {
            return Err(PlasmaError::OutOfRange("depth"));
        }
        let operation = PlasmaOperation::from_code(operation)
            .ok_or(PlasmaError::InvalidOption { field: "operation", code: operation })?;
        Ok(Self {
            alpha_phase,
            phase,
            red_phase,
            green_phase,
            blue_phase,
            circles,
            scale,
            depth: depth as u8,
            operation,
            aperture,
        })
    }

    /// The canonicalized authored alpha phase in turns.
    #[must_use]
    pub const fn alpha_phase(self) -> f64 {
        self.alpha_phase
    }

    /// The canonicalized authored global phase in turns.
    #[must_use]
    pub const fn phase(self) -> f64 {
        self.phase
    }

    /// The canonicalized authored red phase in turns.
    #[must_use]
    pub const fn red_phase(self) -> f64 {
        self.red_phase
    }

    /// The canonicalized authored green phase in turns.
    #[must_use]
    pub const fn green_phase(self) -> f64 {
        self.green_phase
    }

    /// The canonicalized authored blue phase in turns.
    #[must_use]
    pub const fn blue_phase(self) -> f64 {
        self.blue_phase
    }

    /// The canonicalized first circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_1_center(self) -> [f64; 3] {
        self.circles[0].center
    }

    /// The first circle field weight.
    #[must_use]
    pub const fn circle_1_weight(self) -> f64 {
        self.circles[0].weight
    }

    /// The first circle radius scale.
    #[must_use]
    pub const fn circle_1_scale(self) -> f64 {
        self.circles[0].scale
    }

    /// The first circle profile selector.
    #[must_use]
    pub const fn circle_1_type(self) -> PlasmaCircleType {
        self.circles[0].profile
    }

    /// The canonicalized second circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_2_center(self) -> [f64; 3] {
        self.circles[1].center
    }

    /// The second circle field weight.
    #[must_use]
    pub const fn circle_2_weight(self) -> f64 {
        self.circles[1].weight
    }

    /// The second circle radius scale.
    #[must_use]
    pub const fn circle_2_scale(self) -> f64 {
        self.circles[1].scale
    }

    /// The second circle profile selector.
    #[must_use]
    pub const fn circle_2_type(self) -> PlasmaCircleType {
        self.circles[1].profile
    }

    /// The canonicalized third circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_3_center(self) -> [f64; 3] {
        self.circles[2].center
    }

    /// The third circle field weight.
    #[must_use]
    pub const fn circle_3_weight(self) -> f64 {
        self.circles[2].weight
    }

    /// The third circle radius scale.
    #[must_use]
    pub const fn circle_3_scale(self) -> f64 {
        self.circles[2].scale
    }

    /// The third circle profile selector.
    #[must_use]
    pub const fn circle_3_type(self) -> PlasmaCircleType {
        self.circles[2].profile
    }

    /// The canonicalized fourth circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_4_center(self) -> [f64; 3] {
        self.circles[3].center
    }

    /// The fourth circle field weight.
    #[must_use]
    pub const fn circle_4_weight(self) -> f64 {
        self.circles[3].weight
    }

    /// The fourth circle radius scale.
    #[must_use]
    pub const fn circle_4_scale(self) -> f64 {
        self.circles[3].scale
    }

    /// The fourth circle profile selector.
    #[must_use]
    pub const fn circle_4_type(self) -> PlasmaCircleType {
        self.circles[3].profile
    }

    /// The global radius scale.
    #[must_use]
    pub const fn scale(self) -> f64 {
        self.scale
    }

    /// The validated echo depth in `0..=4`.
    #[must_use]
    pub const fn depth(self) -> u8 {
        self.depth
    }

    /// The validated combining operation.
    #[must_use]
    pub const fn operation(self) -> PlasmaOperation {
        self.operation
    }

    /// The active physical aperture, if the generator overrides the project.
    pub const fn aperture(self) -> Option<GeneratorAperture> {
        self.aperture
    }

    /// Hashes the full authored grade identity in canonical schema order.
    ///
    /// All canonical fields participate, including inactive weights, zero
    /// centers, depth zero, enum identities and phase values that may agree on
    /// one frame. Derived radii, frame dimensions and locale text never do.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.alpha_phase.to_bits().hash(state);
        self.phase.to_bits().hash(state);
        self.red_phase.to_bits().hash(state);
        self.green_phase.to_bits().hash(state);
        self.blue_phase.to_bits().hash(state);
        for circle in &self.circles {
            for component in circle.center {
                component.to_bits().hash(state);
            }
            circle.weight.to_bits().hash(state);
            circle.scale.to_bits().hash(state);
            circle.profile.code().hash(state);
        }
        self.scale.to_bits().hash(state);
        self.depth.hash(state);
        self.operation.code().hash(state);
        self.aperture.hash(state);
    }
}

impl Default for PlasmaGrade {
    fn default() -> Self {
        Self::new(PlasmaParameters::default()).expect("Plasma schema defaults are valid")
    }
}

impl PartialEq for PlasmaGrade {
    fn eq(&self, other: &Self) -> bool {
        self.alpha_phase.to_bits() == other.alpha_phase.to_bits()
            && self.phase.to_bits() == other.phase.to_bits()
            && self.red_phase.to_bits() == other.red_phase.to_bits()
            && self.green_phase.to_bits() == other.green_phase.to_bits()
            && self.blue_phase.to_bits() == other.blue_phase.to_bits()
            // Validated circles contain only finite components and canonical zeros.
            && self.circles == other.circles
            && self.scale.to_bits() == other.scale.to_bits()
            && self.depth == other.depth
            && self.operation == other.operation
            && self.aperture == other.aperture
    }
}

impl Eq for PlasmaGrade {}

impl Hash for PlasmaGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

/// Error from the cancellable Plasma adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum PlasmaControlledError<E> {
    /// Domain, extent, allocation or computation failure.
    Plasma(PlasmaError),
    /// The caller's cancellation checkpoint returned an error.
    Checkpoint(E),
}

impl<E> From<PlasmaError> for PlasmaControlledError<E> {
    fn from(error: PlasmaError) -> Self {
        Self::Plasma(error)
    }
}

const TAU: f64 = std::f64::consts::TAU;
const CHANNEL_BASELINE: [f64; 4] = [0.0, 1.0 / 3.0, 2.0 / 3.0, 0.0];

fn frame_pixel_count(width: usize, height: usize) -> Result<usize, PlasmaError> {
    if width > u32::MAX as usize || height > u32::MAX as usize {
        return Err(PlasmaError::ExtentOverflow);
    }
    let total_u64 = (width as u64).checked_mul(height as u64).ok_or(PlasmaError::ExtentOverflow)?;
    if total_u64 > u64::from(u32::MAX) {
        return Err(PlasmaError::ExtentOverflow);
    }
    Ok(total_u64 as usize)
}

fn profile(kind: PlasmaCircleType, q: f64) -> f64 {
    match kind {
        PlasmaCircleType::Rings => 0.5 + 0.5 * (TAU * 2.0 * q).cos(),
        PlasmaCircleType::Bands => {
            let scaled = 2.0 * q;
            let frac = scaled - scaled.floor();
            let frac = if frac >= 1.0 { 0.0 } else { frac };
            1.0 - (2.0 * frac - 1.0).abs()
        }
        PlasmaCircleType::Core => {
            let scaled = 2.0 * q;
            (-(scaled * scaled)).exp()
        }
        PlasmaCircleType::Ripple => {
            let scaled = 2.0 * q;
            1.0 / (1.0 + scaled * scaled)
        }
    }
}

fn echo_profile(kind: PlasmaCircleType, q: f64, depth: u8) -> f64 {
    // Both periodic profiles repeat every half turn in q, exactly the
    // spacing of an echo. Their normalized sum is the first tap.
    if depth == 0 || matches!(kind, PlasmaCircleType::Rings | PlasmaCircleType::Bands) {
        return profile(kind, q);
    }
    let mut sum = 0.0_f64;
    let mut norm = 0.0_f64;
    let mut weight = 1.0_f64;
    for tap in 0..=depth {
        sum += weight * profile(kind, q + f64::from(tap) * 0.5);
        norm += weight;
        weight *= 0.5;
    }
    sum / norm
}

fn combine_fields(operation: PlasmaOperation, fields: [f64; 4]) -> f64 {
    match operation {
        PlasmaOperation::Average => (fields[0] + fields[1] + fields[2] + fields[3]) / 4.0,
        PlasmaOperation::Maximum => fields[0].max(fields[1]).max(fields[2]).max(fields[3]),
        PlasmaOperation::Minimum => fields[0].min(fields[1]).min(fields[2]).min(fields[3]),
        PlasmaOperation::Range => {
            let maximum = fields[0].max(fields[1]).max(fields[2]).max(fields[3]);
            let minimum = fields[0].min(fields[1]).min(fields[2]).min(fields[3]);
            maximum - minimum
        }
        PlasmaOperation::Product => fields[0] * fields[1] * fields[2] * fields[3],
    }
}

impl PlasmaGrade {
    fn channel_phases(&self) -> [f64; 4] {
        let offsets = [
            self.red_phase,
            self.green_phase,
            self.blue_phase,
            self.alpha_phase,
        ];
        std::array::from_fn(|i| (self.phase + offsets[i] + CHANNEL_BASELINE[i]).fract())
    }

    fn geometry(&self) -> Geometry {
        Geometry {
            centre: self.circles.map(|c| [c.center[0], c.center[1]]),
            inverse_radius: self.circles.map(|c| 4. / (self.scale * c.scale)),
            aperture: self.aperture,
        }
    }
}

/// Normalized circle geometry is resolved only on the actual raster.
/// Each axis contributes independently to the squared radial distance.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    centre: [[f64; 2]; 4],
    inverse_radius: [f64; 4],
    aperture: Option<GeneratorAperture>,
}

/// Keep the authoring aperture separate from the current allocation. A
/// preceding bounds operation may translate the raster by half a pixel.
#[derive(Clone, Copy)]
pub(crate) struct PlasmaGrid {
    size: [usize; 2],
    aperture: [f64; 2],
    origin: [f64; 2],
    sampling: ImageSampling,
}

impl PlasmaGrid {
    pub(crate) fn new(
        primary: EffectFrameExtent,
        stage: EffectRasterBounds,
        sampling: ImageSampling,
    ) -> Self {
        Self {
            size: [
                stage.extent().width() as usize,
                stage.extent().height() as usize,
            ],
            aperture: [f64::from(primary.width()), f64::from(primary.height())],
            origin: stage.origin_half_pixels().map(|v| v as f64 * 0.5),
            sampling,
        }
    }

    fn unit(width: usize, height: usize) -> Self {
        Self {
            size: [width, height],
            aperture: [width as f64, height as f64],
            origin: [0.; 2],
            sampling: ImageSampling::UNIT_SQUARE,
        }
    }

    fn project(self, geometry: Geometry) -> ProjectedGeometry {
        let aperture = ProjectedAperture::new(
            geometry.aperture,
            self.aperture,
            self.origin,
            self.size,
            self.sampling,
        );
        let pitch = aperture.pitch;
        let short_side = (aperture.size[0] * pitch[0]).min(aperture.size[1] * pitch[1]);
        ProjectedGeometry {
            centre: geometry.centre.map(|center| {
                std::array::from_fn(|i| center[i] * aperture.size[i] + aperture.origin[i])
            }),
            inverse_radius: pitch
                .map(|step| geometry.inverse_radius.map(|r| r * step / short_side)),
            axes: aperture.axes,
        }
    }
}

struct ProjectedGeometry {
    centre: [[f64; 2]; 4],
    inverse_radius: [[f64; 4]; 2],
    axes: [CoveredAxis; 2],
}

impl ProjectedGeometry {
    #[inline]
    fn squared(&self, axis: usize, index: usize) -> [f64; 4] {
        std::array::from_fn(|i| {
            let d = (index as f64 + 0.5 - self.centre[i][axis]) * self.inverse_radius[axis][i];
            d * d
        })
    }
}

/// Renders one validated grade into a caller-owned frame raster.
///
/// The destination is row-major straight RGBA with exactly `width * height`
/// samples. Empty extents are a no-op returning `Ok(false)` before touching
/// the buffer or calling `checkpoint`. A nonempty frame first calls
/// `checkpoint`, then calls it again after every [`PLASMA_CHECKPOINT_STRIDE`]
/// completed pixels. A failure or cancellation can leave
/// partially written samples in this low-level destination; the controlled
/// dispatcher adapter publishes only a fully successful frame.
fn render_plasma_into<E>(
    output: &mut [[f32; 4]],
    grid: PlasmaGrid,
    grade: &PlasmaGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PlasmaControlledError<E>> {
    let [width, height] = grid.size;
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if output.len() != total {
        return Err(PlasmaError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(PlasmaControlledError::Checkpoint)?;

    let field = grid.project(grade.geometry());
    // The four channels differ only by a fixed phase. Rotate the shared
    // oscillator once per pixel, retaining f64 up to the final store.
    let rotations = grade.channel_phases().map(|phase| (TAU * phase).sin_cos());
    let render = |start: usize, mut block: &mut [[f32; 4]]| -> Result<(), PlasmaError> {
        let (mut row, mut first) = (start / width, start % width);
        while !block.is_empty() {
            let (line, rest) = block.split_at_mut(block.len().min(width - first));
            let y_coverage = field.axes[1].coverage(row);
            if y_coverage == 0.
                || first >= field.axes[0].end
                || first + line.len() <= field.axes[0].start
            {
                line.fill([0.; 4]);
                first = 0;
                row += 1;
                block = rest;
                continue;
            }
            let y = field.squared(1, row);
            for (column, pixel) in line.iter_mut().enumerate() {
                let coverage = y_coverage * field.axes[0].coverage(first + column);
                if coverage == 0. {
                    *pixel = [0.; 4];
                    continue;
                }
                let x = field.squared(0, first + column);
                let fields = std::array::from_fn(|i| {
                    let circle = grade.circles[i];
                    let q = (x[i] + y[i]).sqrt();
                    circle.weight * echo_profile(circle.profile, q, grade.depth)
                });
                let s = combine_fields(grade.operation, fields);
                if !s.is_finite() || !fields.iter().all(|v| v.is_finite()) {
                    return Err(PlasmaError::NonFiniteOutput);
                }
                let (sin, cos) = (2. * TAU * s).sin_cos();
                *pixel = rotations.map(|(a, b)| {
                    let value = 0.5 + 0.5 * (cos * b - sin * a);
                    canonical_zero_f32(value.clamp(0., 1.) as f32)
                });
                pixel[3] *= coverage;
            }
            first = 0;
            row += 1;
            block = rest;
        }
        Ok(())
    };

    crate::parallel::render_controlled::<PLASMA_CHECKPOINT_STRIDE, _, _, _>(
        output,
        render,
        PlasmaControlledError::Plasma,
        || checkpoint().map_err(PlasmaControlledError::Checkpoint),
    )?;
    Ok(true)
}

fn canonical_zero_f32(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Renders one full frame of Plasma into a caller-owned straight RGBA buffer.
///
/// `output` must contain exactly `width * height` samples for a nonempty frame.
/// Empty extents return `Ok(false)` without touching the buffer. Every
/// nonempty successful call returns `Ok(true)` and fully overwrites `output`.
///
/// # Errors
///
/// Returns [`PlasmaError`] for a mismatched buffer, an overflowing extent, a
/// failed computation guard or a non-finite result. A failure can leave a
/// partially written buffer; callers that need atomic publication must use the
/// controlled dispatcher adapter instead of this raw helper.
pub fn plasma_frame_f32(
    width: usize,
    height: usize,
    grade: &PlasmaGrade,
    output: &mut [[f32; 4]],
) -> Result<bool, PlasmaError> {
    match render_plasma_into(output, PlasmaGrid::unit(width, height), grade, &mut || {
        Ok::<(), Infallible>(())
    }) {
        Ok(changed) => Ok(changed),
        Err(PlasmaControlledError::Plasma(error)) => Err(error),
        Err(PlasmaControlledError::Checkpoint(never)) => match never {},
    }
}

/// Cancellable adapter for the full-frame CPU dispatcher.
///
/// A fresh full-frame destination is filled first and copied into `pixels`
/// only after every pixel succeeds. A checkpoint error, extent failure or
/// allocation failure therefore leaves the transaction's output untouched.
pub(crate) fn apply_plasma_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    grid: PlasmaGrid,
    grade: &PlasmaGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PlasmaControlledError<E>> {
    let [width, height] = grid.size;
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if pixels.len() != total {
        return Err(PlasmaError::InvalidPixelBuffer.into());
    }
    let mut output: Vec<[f32; 4]> = Vec::new();
    output.try_reserve_exact(total).map_err(|_| PlasmaError::AllocationFailed)?;
    output.resize(total, [0.0_f32; 4]);
    let changed = render_plasma_into(&mut output, grid, grade, checkpoint)?;
    pixels.copy_from_slice(&output);
    Ok(changed)
}

#[cfg(test)]
#[path = "plasma_tests.rs"]
mod tests;
