//! Partial CPU Float32 Plasma (`builtin.plasma`, GEN-05 project-defined v1).
//!
//! This module implements the optional, deliberately bounded v1 contract in
//! `.work/gen05-design.md`. It is not a claim of Adobe/Resolve host parity:
//! the 24 authored controls, their ranges and defaults, the four radial
//! profiles, the echo depth meaning, the five combining operations and the
//! straight-alpha channel synthesis are all project-authored choices.
//!
//! The effect is a pure, stateless, full-frame generator. Every nonempty
//! frame is rebuilt from four procedural circular fields using f64
//! intermediates, with a single f32 rounding at the final store. There is no
//! input, mask, textual source, GPU path, external resource or temporal state.
//! The 15 covered workbook rows expand to 24 controls; the eight frame/host
//! rows and forty Gamut/color-management rows remain outside this v1 contract.

use std::convert::Infallible;
use std::hash::{Hash, Hasher};

/// Default alpha phase in turns.
pub const PLASMA_DEFAULT_ALPHA_PHASE: f64 = 0.4375;
/// Default global phase in turns.
pub const PLASMA_DEFAULT_PHASE: f64 = 0.0;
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

/// Authorable parameters of one `builtin.plasma` node.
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
    circle_1_center: [f64; 3],
    circle_1: f64,
    circle_1_scale: f64,
    circle_1_type: PlasmaCircleType,
    circle_2_center: [f64; 3],
    circle_2: f64,
    circle_2_scale: f64,
    circle_2_type: PlasmaCircleType,
    circle_3_center: [f64; 3],
    circle_3: f64,
    circle_3_scale: f64,
    circle_3_type: PlasmaCircleType,
    circle_4_center: [f64; 3],
    circle_4: f64,
    circle_4_scale: f64,
    circle_4_type: PlasmaCircleType,
    scale: f64,
    depth: u8,
    operation: PlasmaOperation,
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
    /// Builds a grade from the 24 authored controls in canonical schema order.
    ///
    /// The argument order is `alpha_phase, phase, red_phase, green_phase,
    /// blue_phase`, then for each circle `1..4`: `center, weight, scale, type`,
    /// then `scale, depth, operation`. Center arrays are `[x, y, z]`; the z
    /// component must be zero. Types are codes `1..=4`, depth is `0..=4` and
    /// operation codes are `0..=4`.
    ///
    /// # Errors
    ///
    /// Returns [`PlasmaError`] describing the first invalid field; values are
    /// never clamped or replaced by defaults.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        alpha_phase: f64,
        phase: f64,
        red_phase: f64,
        green_phase: f64,
        blue_phase: f64,
        circle_1_center: [f64; 3],
        circle_1: f64,
        circle_1_scale: f64,
        circle_1_type: u8,
        circle_2_center: [f64; 3],
        circle_2: f64,
        circle_2_scale: f64,
        circle_2_type: u8,
        circle_3_center: [f64; 3],
        circle_3: f64,
        circle_3_scale: f64,
        circle_3_type: u8,
        circle_4_center: [f64; 3],
        circle_4: f64,
        circle_4_scale: f64,
        circle_4_type: u8,
        scale: f64,
        depth: i64,
        operation: u8,
    ) -> Result<Self, PlasmaError> {
        let alpha_phase = validate_phase(alpha_phase, "alpha_phase")?;
        let phase = validate_phase(phase, "phase")?;
        let red_phase = validate_phase(red_phase, "red_phase")?;
        let green_phase = validate_phase(green_phase, "green_phase")?;
        let blue_phase = validate_phase(blue_phase, "blue_phase")?;
        let circle_1_center = validate_center(circle_1_center, "circle_1_center")?;
        let circle_1 = validate_field(
            circle_1,
            "circle_1",
            PLASMA_MIN_CIRCLE_WEIGHT,
            PLASMA_MAX_CIRCLE_WEIGHT,
        )?;
        let circle_1_scale = validate_field(
            circle_1_scale,
            "circle_1_scale",
            PLASMA_MIN_SCALE,
            PLASMA_MAX_SCALE,
        )?;
        let circle_1_type = PlasmaCircleType::from_code(circle_1_type)
            .ok_or(PlasmaError::InvalidOption { field: "circle_1_type", code: circle_1_type })?;
        let circle_2_center = validate_center(circle_2_center, "circle_2_center")?;
        let circle_2 = validate_field(
            circle_2,
            "circle_2",
            PLASMA_MIN_CIRCLE_WEIGHT,
            PLASMA_MAX_CIRCLE_WEIGHT,
        )?;
        let circle_2_scale = validate_field(
            circle_2_scale,
            "circle_2_scale",
            PLASMA_MIN_SCALE,
            PLASMA_MAX_SCALE,
        )?;
        let circle_2_type = PlasmaCircleType::from_code(circle_2_type)
            .ok_or(PlasmaError::InvalidOption { field: "circle_2_type", code: circle_2_type })?;
        let circle_3_center = validate_center(circle_3_center, "circle_3_center")?;
        let circle_3 = validate_field(
            circle_3,
            "circle_3",
            PLASMA_MIN_CIRCLE_WEIGHT,
            PLASMA_MAX_CIRCLE_WEIGHT,
        )?;
        let circle_3_scale = validate_field(
            circle_3_scale,
            "circle_3_scale",
            PLASMA_MIN_SCALE,
            PLASMA_MAX_SCALE,
        )?;
        let circle_3_type = PlasmaCircleType::from_code(circle_3_type)
            .ok_or(PlasmaError::InvalidOption { field: "circle_3_type", code: circle_3_type })?;
        let circle_4_center = validate_center(circle_4_center, "circle_4_center")?;
        let circle_4 = validate_field(
            circle_4,
            "circle_4",
            PLASMA_MIN_CIRCLE_WEIGHT,
            PLASMA_MAX_CIRCLE_WEIGHT,
        )?;
        let circle_4_scale = validate_field(
            circle_4_scale,
            "circle_4_scale",
            PLASMA_MIN_SCALE,
            PLASMA_MAX_SCALE,
        )?;
        let circle_4_type = PlasmaCircleType::from_code(circle_4_type)
            .ok_or(PlasmaError::InvalidOption { field: "circle_4_type", code: circle_4_type })?;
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
            circle_1_center,
            circle_1,
            circle_1_scale,
            circle_1_type,
            circle_2_center,
            circle_2,
            circle_2_scale,
            circle_2_type,
            circle_3_center,
            circle_3,
            circle_3_scale,
            circle_3_type,
            circle_4_center,
            circle_4,
            circle_4_scale,
            circle_4_type,
            scale,
            depth: depth as u8,
            operation,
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
        self.circle_1_center
    }

    /// The first circle field weight.
    #[must_use]
    pub const fn circle_1_weight(self) -> f64 {
        self.circle_1
    }

    /// The first circle radius scale.
    #[must_use]
    pub const fn circle_1_scale(self) -> f64 {
        self.circle_1_scale
    }

    /// The first circle profile selector.
    #[must_use]
    pub const fn circle_1_type(self) -> PlasmaCircleType {
        self.circle_1_type
    }

    /// The canonicalized second circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_2_center(self) -> [f64; 3] {
        self.circle_2_center
    }

    /// The second circle field weight.
    #[must_use]
    pub const fn circle_2_weight(self) -> f64 {
        self.circle_2
    }

    /// The second circle radius scale.
    #[must_use]
    pub const fn circle_2_scale(self) -> f64 {
        self.circle_2_scale
    }

    /// The second circle profile selector.
    #[must_use]
    pub const fn circle_2_type(self) -> PlasmaCircleType {
        self.circle_2_type
    }

    /// The canonicalized third circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_3_center(self) -> [f64; 3] {
        self.circle_3_center
    }

    /// The third circle field weight.
    #[must_use]
    pub const fn circle_3_weight(self) -> f64 {
        self.circle_3
    }

    /// The third circle radius scale.
    #[must_use]
    pub const fn circle_3_scale(self) -> f64 {
        self.circle_3_scale
    }

    /// The third circle profile selector.
    #[must_use]
    pub const fn circle_3_type(self) -> PlasmaCircleType {
        self.circle_3_type
    }

    /// The canonicalized fourth circle center `[x, y, 0]`.
    #[must_use]
    pub const fn circle_4_center(self) -> [f64; 3] {
        self.circle_4_center
    }

    /// The fourth circle field weight.
    #[must_use]
    pub const fn circle_4_weight(self) -> f64 {
        self.circle_4
    }

    /// The fourth circle radius scale.
    #[must_use]
    pub const fn circle_4_scale(self) -> f64 {
        self.circle_4_scale
    }

    /// The fourth circle profile selector.
    #[must_use]
    pub const fn circle_4_type(self) -> PlasmaCircleType {
        self.circle_4_type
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

    /// Hashes the full authored grade identity in canonical schema order.
    ///
    /// All 24 canonical fields participate, including inactive weights, zero
    /// centers, depth zero, enum identities and phase values that may agree on
    /// one frame. Derived radii, frame dimensions and locale text never do.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.alpha_phase.to_bits().hash(state);
        self.phase.to_bits().hash(state);
        self.red_phase.to_bits().hash(state);
        self.green_phase.to_bits().hash(state);
        self.blue_phase.to_bits().hash(state);
        for component in self.circle_1_center {
            component.to_bits().hash(state);
        }
        self.circle_1.to_bits().hash(state);
        self.circle_1_scale.to_bits().hash(state);
        self.circle_1_type.code().hash(state);
        for component in self.circle_2_center {
            component.to_bits().hash(state);
        }
        self.circle_2.to_bits().hash(state);
        self.circle_2_scale.to_bits().hash(state);
        self.circle_2_type.code().hash(state);
        for component in self.circle_3_center {
            component.to_bits().hash(state);
        }
        self.circle_3.to_bits().hash(state);
        self.circle_3_scale.to_bits().hash(state);
        self.circle_3_type.code().hash(state);
        for component in self.circle_4_center {
            component.to_bits().hash(state);
        }
        self.circle_4.to_bits().hash(state);
        self.circle_4_scale.to_bits().hash(state);
        self.circle_4_type.code().hash(state);
        self.scale.to_bits().hash(state);
        self.depth.hash(state);
        self.operation.code().hash(state);
    }
}

impl Default for PlasmaGrade {
    fn default() -> Self {
        Self {
            alpha_phase: PLASMA_DEFAULT_ALPHA_PHASE,
            phase: PLASMA_DEFAULT_PHASE,
            red_phase: PLASMA_DEFAULT_RED_PHASE,
            green_phase: PLASMA_DEFAULT_GREEN_PHASE,
            blue_phase: PLASMA_DEFAULT_BLUE_PHASE,
            circle_1_center: PLASMA_DEFAULT_CIRCLE_1_CENTER,
            circle_1: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_1_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_1_type: PlasmaCircleType::Rings,
            circle_2_center: PLASMA_DEFAULT_CIRCLE_2_CENTER,
            circle_2: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_2_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_2_type: PlasmaCircleType::Bands,
            circle_3_center: PLASMA_DEFAULT_CIRCLE_3_CENTER,
            circle_3: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_3_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_3_type: PlasmaCircleType::Bands,
            circle_4_center: PLASMA_DEFAULT_CIRCLE_4_CENTER,
            circle_4: PLASMA_DEFAULT_CIRCLE_WEIGHT,
            circle_4_scale: PLASMA_DEFAULT_CIRCLE_SCALE,
            circle_4_type: PlasmaCircleType::Bands,
            scale: PLASMA_DEFAULT_SCALE,
            depth: 0,
            operation: PlasmaOperation::Average,
        }
    }
}

impl PartialEq for PlasmaGrade {
    fn eq(&self, other: &Self) -> bool {
        self.alpha_phase.to_bits() == other.alpha_phase.to_bits()
            && self.phase.to_bits() == other.phase.to_bits()
            && self.red_phase.to_bits() == other.red_phase.to_bits()
            && self.green_phase.to_bits() == other.green_phase.to_bits()
            && self.blue_phase.to_bits() == other.blue_phase.to_bits()
            && self.circle_1_center.map(f64::to_bits) == other.circle_1_center.map(f64::to_bits)
            && self.circle_1.to_bits() == other.circle_1.to_bits()
            && self.circle_1_scale.to_bits() == other.circle_1_scale.to_bits()
            && self.circle_1_type == other.circle_1_type
            && self.circle_2_center.map(f64::to_bits) == other.circle_2_center.map(f64::to_bits)
            && self.circle_2.to_bits() == other.circle_2.to_bits()
            && self.circle_2_scale.to_bits() == other.circle_2_scale.to_bits()
            && self.circle_2_type == other.circle_2_type
            && self.circle_3_center.map(f64::to_bits) == other.circle_3_center.map(f64::to_bits)
            && self.circle_3.to_bits() == other.circle_3.to_bits()
            && self.circle_3_scale.to_bits() == other.circle_3_scale.to_bits()
            && self.circle_3_type == other.circle_3_type
            && self.circle_4_center.map(f64::to_bits) == other.circle_4_center.map(f64::to_bits)
            && self.circle_4.to_bits() == other.circle_4.to_bits()
            && self.circle_4_scale.to_bits() == other.circle_4_scale.to_bits()
            && self.circle_4_type == other.circle_4_type
            && self.scale.to_bits() == other.scale.to_bits()
            && self.depth == other.depth
            && self.operation == other.operation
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

/// Renders one validated grade into a caller-owned frame raster.
///
/// The destination is row-major straight RGBA with exactly `width * height`
/// samples. Empty extents are a no-op returning `Ok(false)` before touching
/// the buffer or calling `checkpoint`. A nonempty frame first calls
/// `checkpoint`, then calls it again after every [`PLASMA_CHECKPOINT_STRIDE`]
/// processed pixels in raster order. A failure or cancellation can leave
/// partially written samples in this low-level destination; the controlled
/// dispatcher adapter publishes only a fully successful frame.
fn render_plasma_into<E>(
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PlasmaGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PlasmaControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if output.len() != total {
        return Err(PlasmaError::InvalidPixelBuffer.into());
    }
    checkpoint().map_err(PlasmaControlledError::Checkpoint)?;

    let width_f = width as f64;
    let height_f = height as f64;
    let minimum_dimension = width_f.min(height_f);
    let half_width = width_f / 2.0;
    let half_height = height_f / 2.0;
    let center_project = |center: [f64; 3]| -> [f64; 2] {
        [
            (center[0] - 0.5) * width_f / minimum_dimension,
            (center[1] - 0.5) * height_f / minimum_dimension,
        ]
    };
    let centers = [
        center_project(grade.circle_1_center),
        center_project(grade.circle_2_center),
        center_project(grade.circle_3_center),
        center_project(grade.circle_4_center),
    ];
    let radii = [
        0.25 * grade.scale * grade.circle_1_scale,
        0.25 * grade.scale * grade.circle_2_scale,
        0.25 * grade.scale * grade.circle_3_scale,
        0.25 * grade.scale * grade.circle_4_scale,
    ];
    let weights = [
        grade.circle_1,
        grade.circle_2,
        grade.circle_3,
        grade.circle_4,
    ];
    let types = [
        grade.circle_1_type,
        grade.circle_2_type,
        grade.circle_3_type,
        grade.circle_4_type,
    ];
    let channel_phases = [
        grade.red_phase,
        grade.green_phase,
        grade.blue_phase,
        grade.alpha_phase,
    ];

    let mut processed = 0_usize;
    for row in 0..height {
        let y = (row as f64 + 0.5 - half_height) / minimum_dimension;
        for column in 0..width {
            let x = (column as f64 + 0.5 - half_width) / minimum_dimension;
            let mut fields = [0.0_f64; 4];
            for index in 0..4 {
                let q = (x - centers[index][0]).hypot(y - centers[index][1]) / radii[index];
                let field = weights[index] * echo_profile(types[index], q, grade.depth);
                if !field.is_finite() {
                    return Err(PlasmaError::NonFiniteOutput.into());
                }
                fields[index] = field;
            }
            let s = combine_fields(grade.operation, fields);
            if !s.is_finite() {
                return Err(PlasmaError::NonFiniteOutput.into());
            }
            let mut pixel = [0.0_f32; 4];
            for channel in 0..4 {
                let u = 2.0 * s + grade.phase + channel_phases[channel] + CHANNEL_BASELINE[channel];
                let value = 0.5 + 0.5 * (TAU * u).cos();
                let rounded = value as f32;
                if !value.is_finite() || !rounded.is_finite() {
                    return Err(PlasmaError::NonFiniteOutput.into());
                }
                pixel[channel] = canonical_zero_f32(rounded);
            }
            output[row * width + column] = pixel;
            processed += 1;
            if processed.is_multiple_of(PLASMA_CHECKPOINT_STRIDE) {
                checkpoint().map_err(PlasmaControlledError::Checkpoint)?;
            }
        }
    }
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
    match render_plasma_into(output, width, height, grade, &mut || {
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
    width: usize,
    height: usize,
    grade: &PlasmaGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PlasmaControlledError<E>> {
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
    let changed = render_plasma_into(&mut output, width, height, grade, checkpoint)?;
    pixels.copy_from_slice(&output);
    Ok(changed)
}

#[cfg(test)]
#[path = "plasma_tests.rs"]
mod tests;
