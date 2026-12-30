//! Full-frame Float32 Ball Action (`builtin.ball_action`, SIM-07).
//!
//! The effect is stateless and pure. A frame is divided into a grid of cells;
//! every nonempty cell becomes one lit, textured 2D disk ("ball") anchored at
//! the nominal cell center and painted in row-major cell order with standard
//! source-over compositing in a premultiplied f32 accumulator. Coverage is a
//! fixed 4x4 stratified geometric antialiasing count. Rotation and twist only
//! reorient the local texture frame; they never move or rotate the silhouette.
//! Both backends share the grade, global orientation, lights and noise seeds.

use std::convert::Infallible;
use std::hash::{Hash, Hasher};

use crate::noise_hash;

/// Default authored grid spacing, in pixels.
pub const BALL_ACTION_DEFAULT_GRID_SPACING: f64 = 5.0;
/// Lowest authored grid spacing, in pixels.
pub const BALL_ACTION_MIN_GRID_SPACING: f64 = 0.0;
/// Highest authored grid spacing, in pixels.
pub const BALL_ACTION_MAX_GRID_SPACING: f64 = 50.0;
/// Default authored ball size, in percent of the grid pitch.
pub const BALL_ACTION_DEFAULT_BALL_SIZE: f64 = 100.0;
/// Lowest authored ball size.
pub const BALL_ACTION_MIN_BALL_SIZE: f64 = 0.0;
/// Highest authored ball size.
pub const BALL_ACTION_MAX_BALL_SIZE: f64 = 2000.0;
/// Default authored coloring code (Balanced).
pub const BALL_ACTION_DEFAULT_COLORING: u8 = 2;
/// Default authored shading, a unitless signed relief in `[-100, 100]`.
pub const BALL_ACTION_DEFAULT_SHADING: f64 = -75.0;
/// Lowest authored shading.
pub const BALL_ACTION_MIN_SHADING: f64 = -100.0;
/// Highest authored shading.
pub const BALL_ACTION_MAX_SHADING: f64 = 100.0;
/// Default authored scatter magnitude, in pixels.
pub const BALL_ACTION_DEFAULT_SCATTER: f64 = 0.0;
/// Lowest authored scatter, in pixels.
pub const BALL_ACTION_MIN_SCATTER: f64 = -1024.0;
/// Highest authored scatter, in pixels.
pub const BALL_ACTION_MAX_SCATTER: f64 = 1024.0;
/// Default authored scatter direction, in degrees.
pub const BALL_ACTION_DEFAULT_SCATTER_MOTION: f64 = 0.0;
/// Default authored displacement, in pixels.
pub const BALL_ACTION_DEFAULT_DISPLACE: f64 = 0.0;
/// Lowest authored displacement, in pixels.
pub const BALL_ACTION_MIN_DISPLACE: f64 = -1024.0;
/// Highest authored displacement, in pixels.
pub const BALL_ACTION_MAX_DISPLACE: f64 = 1024.0;
/// Default authored displace-property code (Brightness).
pub const BALL_ACTION_DEFAULT_DISPLACE_PROPERTY: u8 = 4;
/// Default authored twist angle, in degrees.
pub const BALL_ACTION_DEFAULT_TWIST_ANGLE: f64 = 0.0;
/// Default authored twist-property code (Horizontal Position).
pub const BALL_ACTION_DEFAULT_TWIST_PROPERTY: u8 = 1;
/// Default authored rotation-axis code (X Axis).
pub const BALL_ACTION_DEFAULT_ROTATION_AXIS: u8 = 1;
/// Default authored rotation, in degrees.
pub const BALL_ACTION_DEFAULT_ROTATION: f64 = 0.0;

/// Fixed salt for the per-ball scatter-angle stream.
pub const BALL_ACTION_SALT_SCATTER_ANGLE: u32 = 0x5343_4154;
/// Fixed salt for the per-ball scatter-radius stream.
pub const BALL_ACTION_SALT_SCATTER_RADIUS: u32 = 0x5241_4449;
/// Fixed salt for the per-ball seeded-jitter stream.
pub const BALL_ACTION_SALT_JITTER: u32 = 0x4A49_5454;

/// One bilingual enum option label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BallActionOption {
    /// The stable numeric schema code.
    pub code: u8,
    /// Chinese label shown in localized UI/schema metadata.
    pub zh: &'static str,
    /// English label shown in localized UI/schema metadata.
    pub en: &'static str,
}

/// Coloring options in authoritative code order.
pub const BALL_ACTION_COLORING_OPTIONS: [BallActionOption; 3] = [
    BallActionOption { code: 1, zh: "鲜明", en: "Crisp" },
    BallActionOption { code: 2, zh: "均衡", en: "Balanced" },
    BallActionOption { code: 3, zh: "平滑", en: "Smooth" },
];

/// Displace-property options in authoritative code order.
pub const BALL_ACTION_DISPLACE_PROPERTY_OPTIONS: [BallActionOption; 9] = [
    BallActionOption { code: 1, zh: "红", en: "Red" },
    BallActionOption { code: 2, zh: "绿", en: "Green" },
    BallActionOption { code: 3, zh: "蓝", en: "Blue" },
    BallActionOption { code: 4, zh: "亮度", en: "Brightness" },
    BallActionOption { code: 5, zh: "透明度", en: "Alpha" },
    BallActionOption { code: 6, zh: "色相", en: "Hue" },
    BallActionOption { code: 7, zh: "饱和度", en: "Saturation" },
    BallActionOption {
        code: 8, zh: "水平位置", en: "Horizontal Position"
    },
    BallActionOption {
        code: 9, zh: "垂直位置", en: "Vertical Position"
    },
];

/// Twist-property options in authoritative code order.
pub const BALL_ACTION_TWIST_PROPERTY_OPTIONS: [BallActionOption; 13] = [
    BallActionOption {
        code: 1, zh: "水平位置", en: "Horizontal Position"
    },
    BallActionOption {
        code: 2, zh: "垂直位置", en: "Vertical Position"
    },
    BallActionOption {
        code: 3, zh: "中心半径", en: "Radius from Center"
    },
    BallActionOption { code: 4, zh: "亮度", en: "Brightness" },
    BallActionOption { code: 5, zh: "红", en: "Red" },
    BallActionOption { code: 6, zh: "绿", en: "Green" },
    BallActionOption { code: 7, zh: "蓝", en: "Blue" },
    BallActionOption { code: 8, zh: "透明度", en: "Alpha" },
    BallActionOption { code: 9, zh: "色相", en: "Hue" },
    BallActionOption { code: 10, zh: "饱和度", en: "Saturation" },
    BallActionOption {
        code: 11,
        zh: "水平亮度梯度",
        en: "Horizontal Luminance Gradient",
    },
    BallActionOption {
        code: 12,
        zh: "垂直亮度梯度",
        en: "Vertical Luminance Gradient",
    },
    BallActionOption { code: 13, zh: "随机抖动", en: "Seeded Jitter" },
];

/// Rotation-axis options in authoritative code order.
pub const BALL_ACTION_ROTATION_AXIS_OPTIONS: [BallActionOption; 9] = [
    BallActionOption { code: 1, zh: "X 轴", en: "X Axis" },
    BallActionOption { code: 2, zh: "Y 轴", en: "Y Axis" },
    BallActionOption { code: 3, zh: "Z 轴", en: "Z Axis" },
    BallActionOption { code: 4, zh: "XY 对角", en: "XY Diagonal" },
    BallActionOption { code: 5, zh: "XZ 对角", en: "XZ Diagonal" },
    BallActionOption { code: 6, zh: "YZ 对角", en: "YZ Diagonal" },
    BallActionOption { code: 7, zh: "XYZ 对角", en: "XYZ Diagonal" },
    BallActionOption {
        code: 8, zh: "XY 反对角", en: "XY Anti-diagonal"
    },
    BallActionOption {
        code: 9, zh: "XZ 反对角", en: "XZ Anti-diagonal"
    },
];

/// A validated coloring code (1..=3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BallActionColoring {
    /// Nearest owned texel.
    Crisp = 1,
    /// Bilinear filtered owned texels.
    Balanced = 2,
    /// Normalized separable 1-2-1 tent over bilinear taps.
    Smooth = 3,
}

impl BallActionColoring {
    /// Resolves a numeric schema code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Crisp),
            2 => Some(Self::Balanced),
            3 => Some(Self::Smooth),
            _ => None,
        }
    }

    /// Resolves a persisted enum key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_code(key.parse::<u8>().ok()?)
    }

    /// The stable numeric schema code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable persisted enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Crisp => "1",
            Self::Balanced => "2",
            Self::Smooth => "3",
        }
    }

    /// Alias for [`Self::key`], matching the schema's `as_key` wording.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        self.key()
    }

    /// The bilingual option label record for this coloring.
    #[must_use]
    pub fn option(self) -> &'static BallActionOption {
        &BALL_ACTION_COLORING_OPTIONS[(self.code() - 1) as usize]
    }
}

/// A validated displace-property code (1..=9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BallActionDisplaceProperty {
    /// Premultiplied cell-mean red.
    Red = 1,
    /// Premultiplied cell-mean green.
    Green = 2,
    /// Premultiplied cell-mean blue.
    Blue = 3,
    /// Premultiplied cell-mean luma.
    Brightness = 4,
    /// Cell-mean alpha.
    Alpha = 5,
    /// HSV hue of the straight cell-mean color.
    Hue = 6,
    /// HSV saturation of the straight cell-mean color.
    Saturation = 7,
    /// Normalized nominal cell anchor x.
    HorizontalPosition = 8,
    /// Normalized nominal cell anchor y.
    VerticalPosition = 9,
}

impl BallActionDisplaceProperty {
    /// Resolves a numeric schema code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Red),
            2 => Some(Self::Green),
            3 => Some(Self::Blue),
            4 => Some(Self::Brightness),
            5 => Some(Self::Alpha),
            6 => Some(Self::Hue),
            7 => Some(Self::Saturation),
            8 => Some(Self::HorizontalPosition),
            9 => Some(Self::VerticalPosition),
            _ => None,
        }
    }

    /// Resolves a persisted enum key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_code(key.parse::<u8>().ok()?)
    }

    /// The stable numeric schema code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable persisted enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Red => "1",
            Self::Green => "2",
            Self::Blue => "3",
            Self::Brightness => "4",
            Self::Alpha => "5",
            Self::Hue => "6",
            Self::Saturation => "7",
            Self::HorizontalPosition => "8",
            Self::VerticalPosition => "9",
        }
    }

    /// Alias for [`Self::key`], matching the schema's `as_key` wording.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        self.key()
    }

    /// The bilingual option label record for this property.
    #[must_use]
    pub fn option(self) -> &'static BallActionOption {
        &BALL_ACTION_DISPLACE_PROPERTY_OPTIONS[(self.code() - 1) as usize]
    }
}

/// A validated twist-property code (1..=13).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BallActionTwistProperty {
    /// Nominal anchor x fraction.
    HorizontalPosition = 1,
    /// Nominal anchor y fraction.
    VerticalPosition = 2,
    /// Normalized radius from the frame center.
    RadiusFromCenter = 3,
    /// Cell-mean luma.
    Brightness = 4,
    /// Premultiplied cell-mean red.
    Red = 5,
    /// Premultiplied cell-mean green.
    Green = 6,
    /// Premultiplied cell-mean blue.
    Blue = 7,
    /// Cell-mean alpha.
    Alpha = 8,
    /// Straight HSV hue.
    Hue = 9,
    /// Straight HSV saturation.
    Saturation = 10,
    /// Right/left cell-mean luma difference.
    HorizontalLuminanceGradient = 11,
    /// Below/above cell-mean luma difference.
    VerticalLuminanceGradient = 12,
    /// Per-ball fixed hash value.
    SeededJitter = 13,
}

impl BallActionTwistProperty {
    /// Resolves a numeric schema code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::HorizontalPosition),
            2 => Some(Self::VerticalPosition),
            3 => Some(Self::RadiusFromCenter),
            4 => Some(Self::Brightness),
            5 => Some(Self::Red),
            6 => Some(Self::Green),
            7 => Some(Self::Blue),
            8 => Some(Self::Alpha),
            9 => Some(Self::Hue),
            10 => Some(Self::Saturation),
            11 => Some(Self::HorizontalLuminanceGradient),
            12 => Some(Self::VerticalLuminanceGradient),
            13 => Some(Self::SeededJitter),
            _ => None,
        }
    }

    /// Resolves a persisted enum key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_code(key.parse::<u8>().ok()?)
    }

    /// The stable numeric schema code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable persisted enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::HorizontalPosition => "1",
            Self::VerticalPosition => "2",
            Self::RadiusFromCenter => "3",
            Self::Brightness => "4",
            Self::Red => "5",
            Self::Green => "6",
            Self::Blue => "7",
            Self::Alpha => "8",
            Self::Hue => "9",
            Self::Saturation => "10",
            Self::HorizontalLuminanceGradient => "11",
            Self::VerticalLuminanceGradient => "12",
            Self::SeededJitter => "13",
        }
    }

    /// Alias for [`Self::key`], matching the schema's `as_key` wording.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        self.key()
    }

    /// The bilingual option label record for this property.
    #[must_use]
    pub fn option(self) -> &'static BallActionOption {
        &BALL_ACTION_TWIST_PROPERTY_OPTIONS[(self.code() - 1) as usize]
    }
}

/// A validated rotation-axis code (1..=9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BallActionRotationAxis {
    /// `(1, 0, 0)`.
    XAxis = 1,
    /// `(0, 1, 0)`.
    YAxis = 2,
    /// `(0, 0, 1)`.
    ZAxis = 3,
    /// `(1, 1, 0)`.
    XyDiagonal = 4,
    /// `(1, 0, 1)`.
    XzDiagonal = 5,
    /// `(0, 1, 1)`.
    YzDiagonal = 6,
    /// `(1, 1, 1)`.
    XyzDiagonal = 7,
    /// `(1, -1, 0)`.
    XyAntiDiagonal = 8,
    /// `(1, 0, -1)`.
    XzAntiDiagonal = 9,
}

impl BallActionRotationAxis {
    /// Resolves a numeric schema code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::XAxis),
            2 => Some(Self::YAxis),
            3 => Some(Self::ZAxis),
            4 => Some(Self::XyDiagonal),
            5 => Some(Self::XzDiagonal),
            6 => Some(Self::YzDiagonal),
            7 => Some(Self::XyzDiagonal),
            8 => Some(Self::XyAntiDiagonal),
            9 => Some(Self::XzAntiDiagonal),
            _ => None,
        }
    }

    /// Resolves a persisted enum key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::from_code(key.parse::<u8>().ok()?)
    }

    /// The stable numeric schema code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The stable persisted enum key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::XAxis => "1",
            Self::YAxis => "2",
            Self::ZAxis => "3",
            Self::XyDiagonal => "4",
            Self::XzDiagonal => "5",
            Self::YzDiagonal => "6",
            Self::XyzDiagonal => "7",
            Self::XyAntiDiagonal => "8",
            Self::XzAntiDiagonal => "9",
        }
    }

    /// Alias for [`Self::key`], matching the schema's `as_key` wording.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        self.key()
    }

    /// The bilingual option label record for this axis.
    #[must_use]
    pub fn option(self) -> &'static BallActionOption {
        &BALL_ACTION_ROTATION_AXIS_OPTIONS[(self.code() - 1) as usize]
    }
}

/// Why a [`BallActionGrade`] or its execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BallActionError {
    /// A named authored field is not finite.
    #[error("ball action {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("ball action {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// A numeric option code is outside the codes offered by the schema.
    #[error("ball action {field} code {code} is not offered by the schema")]
    InvalidOption {
        /// The parameter whose code was rejected.
        field: &'static str,
        /// The rejected numeric code.
        code: u8,
    },
    /// A pixel slice does not have exactly `width * height` samples.
    #[error("ball action pixel buffer does not match the frame extent")]
    InvalidPixelBuffer,
    /// The frame extent does not fit the addressable pixel / hash index range.
    #[error("ball action frame extent overflows the addressable range")]
    ExtentOverflow,
    /// The kernel-owned cell-mean table could not be allocated.
    #[error("ball action could not allocate its cell-mean table")]
    AllocationFailed,
    /// A source pixel contains a non-finite channel.
    #[error("ball action source pixel contains a non-finite channel")]
    NonFiniteInput,
    /// A computed accumulation or finalized channel is not a finite f32.
    #[error("ball action computation overflowed to a non-finite value")]
    NonFiniteOutput,
}

/// Authorable parameters of one `builtin.ball_action` node.
///
/// Fields stay private so only a fully validated value can enter the kernel.
/// Validation never clamps authored state; the stored doubles are bit-exact
/// copies of the validated values (negative zero is canonicalized to zero).
#[derive(Clone, Copy, Debug)]
pub struct BallActionGrade {
    grid_spacing: f64,
    ball_size: f64,
    coloring: BallActionColoring,
    shading: f64,
    scatter: f64,
    scatter_motion: f64,
    displace: f64,
    displace_property: BallActionDisplaceProperty,
    twist_angle: f64,
    twist_property: BallActionTwistProperty,
    rotation_axis: BallActionRotationAxis,
    rotation: f64,
}

fn validate_finite(value: f64, field: &'static str) -> Result<f64, BallActionError> {
    if !value.is_finite() {
        return Err(BallActionError::NonFinite(field));
    }
    // Make +0 and -0 one content identity as well as one physical value.
    Ok(if value == 0.0 { 0.0 } else { value })
}

fn validate_field(
    value: f64,
    field: &'static str,
    min: f64,
    max: f64,
) -> Result<f64, BallActionError> {
    let value = validate_finite(value, field)?;
    if !(min..=max).contains(&value) {
        return Err(BallActionError::OutOfRange(field));
    }
    Ok(value)
}

impl BallActionGrade {
    /// Builds a grade from the twelve authored controls in workbook order.
    ///
    /// The argument order is the schema order
    /// `grid_spacing, ball_size, coloring, shading, scatter, scatter_motion,
    /// displace, displace_property, twist_angle, twist_property,
    /// rotation_axis, rotation`.
    ///
    /// # Errors
    ///
    /// Returns [`BallActionError`] describing the first invalid field.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        grid_spacing: f64,
        ball_size: f64,
        coloring: u8,
        shading: f64,
        scatter: f64,
        scatter_motion: f64,
        displace: f64,
        displace_property: u8,
        twist_angle: f64,
        twist_property: u8,
        rotation_axis: u8,
        rotation: f64,
    ) -> Result<Self, BallActionError> {
        let grid_spacing = validate_field(
            grid_spacing,
            "grid_spacing",
            BALL_ACTION_MIN_GRID_SPACING,
            BALL_ACTION_MAX_GRID_SPACING,
        )?;
        let ball_size = validate_field(
            ball_size,
            "ball_size",
            BALL_ACTION_MIN_BALL_SIZE,
            BALL_ACTION_MAX_BALL_SIZE,
        )?;
        let coloring = BallActionColoring::from_code(coloring)
            .ok_or(BallActionError::InvalidOption { field: "coloring", code: coloring })?;
        let shading = validate_field(
            shading,
            "shading",
            BALL_ACTION_MIN_SHADING,
            BALL_ACTION_MAX_SHADING,
        )?;
        let scatter = validate_field(
            scatter,
            "scatter",
            BALL_ACTION_MIN_SCATTER,
            BALL_ACTION_MAX_SCATTER,
        )?;
        let scatter_motion = validate_finite(scatter_motion, "scatter_motion")?;
        let displace = validate_field(
            displace,
            "displace",
            BALL_ACTION_MIN_DISPLACE,
            BALL_ACTION_MAX_DISPLACE,
        )?;
        let displace_property = BallActionDisplaceProperty::from_code(displace_property).ok_or(
            BallActionError::InvalidOption {
                field: "displace_property",
                code: displace_property,
            },
        )?;
        let twist_angle = validate_finite(twist_angle, "twist_angle")?;
        let twist_property = BallActionTwistProperty::from_code(twist_property).ok_or(
            BallActionError::InvalidOption { field: "twist_property", code: twist_property },
        )?;
        let rotation_axis = BallActionRotationAxis::from_code(rotation_axis).ok_or(
            BallActionError::InvalidOption { field: "rotation_axis", code: rotation_axis },
        )?;
        let rotation = validate_finite(rotation, "rotation")?;
        Ok(Self {
            grid_spacing,
            ball_size,
            coloring,
            shading,
            scatter,
            scatter_motion,
            displace,
            displace_property,
            twist_angle,
            twist_property,
            rotation_axis,
            rotation,
        })
    }

    /// The authored grid spacing in pixels.
    #[must_use]
    pub const fn grid_spacing(self) -> f64 {
        self.grid_spacing
    }

    /// The authored ball size in percent of the grid pitch.
    #[must_use]
    pub const fn ball_size(self) -> f64 {
        self.ball_size
    }

    /// The authored coloring rule.
    #[must_use]
    pub const fn coloring(self) -> BallActionColoring {
        self.coloring
    }

    /// The authored signed relief shading in `[-100, 100]`.
    #[must_use]
    pub const fn shading(self) -> f64 {
        self.shading
    }

    /// The authored scatter magnitude in pixels.
    #[must_use]
    pub const fn scatter(self) -> f64 {
        self.scatter
    }

    /// The authored scatter direction in degrees.
    #[must_use]
    pub const fn scatter_motion(self) -> f64 {
        self.scatter_motion
    }

    /// The authored displacement amplitude in pixels.
    #[must_use]
    pub const fn displace(self) -> f64 {
        self.displace
    }

    /// The authored displace property.
    #[must_use]
    pub const fn displace_property(self) -> BallActionDisplaceProperty {
        self.displace_property
    }

    /// The authored twist angle in degrees.
    #[must_use]
    pub const fn twist_angle(self) -> f64 {
        self.twist_angle
    }

    /// The authored twist property.
    #[must_use]
    pub const fn twist_property(self) -> BallActionTwistProperty {
        self.twist_property
    }

    /// The authored rotation axis.
    #[must_use]
    pub const fn rotation_axis(self) -> BallActionRotationAxis {
        self.rotation_axis
    }

    /// The authored rotation in degrees.
    #[must_use]
    pub const fn rotation(self) -> f64 {
        self.rotation
    }

    pub(crate) fn needs_mean(self) -> bool {
        self.ball_size > 0.0
            && ((self.displace != 0.0 && self.displace_property.code() <= 7)
                || (self.twist_angle != 0.0
                    && self.grid_spacing > 1.0
                    && (4..=12).contains(&self.twist_property.code())))
    }

    fn lighting() -> ([f64; 3], [f64; 3]) {
        let light = normalize3([-0.45, 0.65, 0.62]);
        let half = normalize3([light[0], light[1], light[2] + 1.0]);
        (light, half)
    }

    fn orientation(self) -> [[f64; 3]; 3] {
        rotation_matrix(normalize3(axis_vector(self.rotation_axis)), self.rotation)
    }

    /// First local pixel, table side, subpixel period and orientation count.
    /// With a twist driver, cache the eight exact octants which can put
    /// a lookup precisely on an integer boundary.
    /// The device computes aperiodic coordinates directly.
    #[must_use]
    pub fn gpu_texture_lattice(self) -> (i32, u32, u32, u32) {
        let pitch = self.grid_spacing;
        if pitch <= 1.0 || self.ball_size == 0.0 || self.scatter != 0.0 || self.displace != 0.0 {
            return (0, 0, 0, 0);
        }
        // The selected period repeats the exact nominal anchor and cell
        // width. Cover common fractional pitches without an unbounded cache.
        let Some(period) = (1..=16).find(|&n| (pitch * f64::from(n)).fract() == 0.0) else {
            return (0, 0, 0, 0);
        };
        let reach = pitch * self.ball_size / 200.0 + 0.375;
        let origin = 0.5 * (pitch - 1.0);
        let pad = if period > 1 { 0.5 } else { 0.0 };
        let first = (origin - reach - pad).ceil() as i32;
        let last = (origin + reach + pad).floor() as i32;
        let side = (last - first + 1) as u32 * period;
        let orientations = if self.twist_angle == 0.0 { 1 } else { 8 };
        if side * side * orientations > 1024 * 1024 {
            return (0, 0, 0, 0);
        }
        (first, side, period, orientations)
    }

    /// Prepare one periodic UV pattern, including the shortened last cell.
    /// Multiplication by the actual cell extent is done in the same f64
    /// arithmetic as the scalar path. In particular, rotating to an exact
    /// texel boundary must not send a nearest lookup to the opposite side.
    ///
    /// # Errors
    ///
    /// Returns an allocation error if the bounded lattice cannot be reserved.
    pub fn gpu_texture_coordinates(
        self,
        size: [u32; 2],
    ) -> Result<Vec<[[f32; 4]; 2]>, BallActionError> {
        let (start, side, period, orientations) = self.gpu_texture_lattice();
        if side == 0 {
            return Ok(Vec::new());
        }
        let pitch = self.grid_spacing;
        let radius = pitch * self.ball_size / 200.0;
        let last = size.map(|v| {
            let i = (f64::from(v) / pitch).ceil() as usize;
            let (x0, x1) = cell_range(i.saturating_sub(1), pitch, v as usize);
            (x1 - x0) as f64
        });
        let mut samples = Vec::new();
        samples
            .try_reserve_exact((side * side * orientations) as usize)
            .map_err(|_| BallActionError::AllocationFailed)?;
        let rotation = self.orientation();
        let axis = |i: u32| {
            let phase = i / (side / period);
            let index = i % (side / period);
            let (lo, hi) = cell_range(phase as usize, pitch, u32::MAX as usize);
            let position = lo as f64 + f64::from(start) + f64::from(index) + 0.5;
            (
                position - (f64::from(phase) + 0.5) * pitch,
                (hi - lo) as f64,
            )
        };
        let terms = |v: f64, width: f64, n: f64| {
            let full = v * width;
            let tail = v * n;
            [
                full as f32,
                (full - f64::from(full as f32)) as f32,
                tail as f32,
                (tail - f64::from(tail as f32)) as f32,
            ]
        };
        for angle in 0..orientations {
            let rotation = mat_mul(
                rotation,
                rotation_matrix([0., 0., 1.], f64::from(angle) * 45.),
            );
            for j in 0..side {
                let (dy, h) = axis(j);
                for i in 0..side {
                    let (dx, w) = axis(i);
                    let [u, v] = local_uv(hemisphere(dx, dy, radius), rotation);
                    samples.push([terms(u, w, last[0]), terms(v, h, last[1])]);
                }
            }
        }
        Ok(samples)
    }

    /// Geometry and frame-invariant lighting for the full-grid spatial pass.
    /// Pairs retain the residuals of the authored f64 values on f32 devices.
    #[must_use]
    pub fn gpu_controls(self) -> [[f32; 4]; 12] {
        fn pair(a: f64, b: f64) -> [f32; 4] {
            [
                a as f32,
                (a - f64::from(a as f32)) as f32,
                b as f32,
                (b - f64::from(b as f32)) as f32,
            ]
        }
        let pitch = self.grid_spacing.max(1.0);
        let radius = pitch * self.ball_size / 200.0;
        let phase = self.scatter_motion.rem_euclid(360.0).to_radians()
            + if self.scatter < 0.0 {
                std::f64::consts::PI
            } else {
                0.0
            };
        let twist = if pitch == 1.0 || radius == 0.0 {
            0.0
        } else {
            self.twist_angle
        };
        let (light, half) = Self::lighting();
        let rotation = self.orientation();
        [
            pair(pitch, radius),
            pair(self.scatter.abs(), phase),
            pair(self.displace, twist),
            [
                self.coloring.code().into(),
                self.displace_property.code().into(),
                self.twist_property.code().into(),
                self.needs_mean() as u8 as f32,
            ],
            [
                BALL_ACTION_SALT_SCATTER_ANGLE,
                BALL_ACTION_SALT_SCATTER_RADIUS,
                BALL_ACTION_SALT_JITTER,
                0,
            ]
            .map(f32::from_bits),
            [
                light[0] as f32,
                light[1] as f32,
                light[2] as f32,
                (self.shading / 100.0) as f32,
            ],
            [half[0] as f32, half[1] as f32, half[2] as f32, 0.0],
            pair(rotation[0][0], rotation[0][1]),
            pair(rotation[1][0], rotation[1][1]),
            pair(rotation[2][0], rotation[2][1]),
            pair(radius * radius, 0.0),
            pair(0.2126, 0.7152),
        ]
    }

    /// Hashes the full authored grade identity.
    ///
    /// All twelve canonical values participate even when another field makes
    /// one of them visually neutral.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.grid_spacing.to_bits().hash(state);
        self.ball_size.to_bits().hash(state);
        self.coloring.code().hash(state);
        self.shading.to_bits().hash(state);
        self.scatter.to_bits().hash(state);
        self.scatter_motion.to_bits().hash(state);
        self.displace.to_bits().hash(state);
        self.displace_property.code().hash(state);
        self.twist_angle.to_bits().hash(state);
        self.twist_property.code().hash(state);
        self.rotation_axis.code().hash(state);
        self.rotation.to_bits().hash(state);
    }
}

impl Default for BallActionGrade {
    fn default() -> Self {
        Self {
            grid_spacing: BALL_ACTION_DEFAULT_GRID_SPACING,
            ball_size: BALL_ACTION_DEFAULT_BALL_SIZE,
            coloring: BallActionColoring::Balanced,
            shading: BALL_ACTION_DEFAULT_SHADING,
            scatter: BALL_ACTION_DEFAULT_SCATTER,
            scatter_motion: BALL_ACTION_DEFAULT_SCATTER_MOTION,
            displace: BALL_ACTION_DEFAULT_DISPLACE,
            displace_property: BallActionDisplaceProperty::Brightness,
            twist_angle: BALL_ACTION_DEFAULT_TWIST_ANGLE,
            twist_property: BallActionTwistProperty::HorizontalPosition,
            rotation_axis: BallActionRotationAxis::XAxis,
            rotation: BALL_ACTION_DEFAULT_ROTATION,
        }
    }
}

impl PartialEq for BallActionGrade {
    fn eq(&self, other: &Self) -> bool {
        self.grid_spacing.to_bits() == other.grid_spacing.to_bits()
            && self.ball_size.to_bits() == other.ball_size.to_bits()
            && self.coloring == other.coloring
            && self.shading.to_bits() == other.shading.to_bits()
            && self.scatter.to_bits() == other.scatter.to_bits()
            && self.scatter_motion.to_bits() == other.scatter_motion.to_bits()
            && self.displace.to_bits() == other.displace.to_bits()
            && self.displace_property == other.displace_property
            && self.twist_angle.to_bits() == other.twist_angle.to_bits()
            && self.twist_property == other.twist_property
            && self.rotation_axis == other.rotation_axis
            && self.rotation.to_bits() == other.rotation.to_bits()
    }
}

impl Eq for BallActionGrade {}

impl Hash for BallActionGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

/// Error from the cancellable Ball Action adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum BallActionControlledError<E> {
    /// Domain or frame validation failed before any pixel was changed.
    BallAction(BallActionError),
    /// The caller's cancellation checkpoint returned an error.
    Checkpoint(E),
}

impl<E> From<BallActionError> for BallActionControlledError<E> {
    fn from(error: BallActionError) -> Self {
        Self::BallAction(error)
    }
}

const TAU: f64 = std::f64::consts::TAU;
const PI: f64 = std::f64::consts::PI;
const SAMPLE_OFFSETS: [f64; 4] = [0.125, 0.375, 0.625, 0.875];
const SMOOTH_KERNEL: [(f64, f64, f64); 9] = [
    (-1.0, -1.0, 1.0),
    (0.0, -1.0, 2.0),
    (1.0, -1.0, 1.0),
    (-1.0, 0.0, 2.0),
    (0.0, 0.0, 4.0),
    (1.0, 0.0, 2.0),
    (-1.0, 1.0, 1.0),
    (0.0, 1.0, 2.0),
    (1.0, 1.0, 1.0),
];

fn frame_pixel_count(width: usize, height: usize) -> Result<usize, BallActionError> {
    if width > u32::MAX as usize || height > u32::MAX as usize {
        return Err(BallActionError::ExtentOverflow);
    }
    let total_u64 = (width as u64)
        .checked_mul(height as u64)
        .ok_or(BallActionError::ExtentOverflow)?;
    if total_u64 > u64::from(u32::MAX) {
        return Err(BallActionError::ExtentOverflow);
    }
    Ok(total_u64 as usize)
}

fn cell_range(index: usize, pitch: f64, limit: usize) -> (usize, usize) {
    let limit_f = limit as f64;
    let left = index as f64 * pitch;
    let right = (index as f64 + 1.0) * pitch;
    let start = (left - 0.5).ceil().clamp(0.0, limit_f);
    let end = (right - 0.5).ceil().clamp(0.0, limit_f);
    (start as usize, end as usize)
}

fn premultiplied_f64(pixel: [f32; 4]) -> Option<[f64; 4]> {
    let raw_alpha = f64::from(pixel[3]);
    if !raw_alpha.is_finite() {
        return None;
    }
    if pixel[..3].iter().any(|&channel| !f64::from(channel).is_finite()) {
        return None;
    }
    let alpha = raw_alpha.clamp(0.0, 1.0);
    if alpha == 0.0 {
        // Hidden RGB has no premultiplied contribution and is canonicalized.
        return Some([0.0; 4]);
    }
    let mut premultiplied = [0.0; 4];
    for channel in 0..3 {
        premultiplied[channel] = f64::from(pixel[channel]) * alpha;
    }
    premultiplied[3] = alpha;
    Some(premultiplied)
}

fn lerp4(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    let mut out = [0.0; 4];
    for channel in 0..4 {
        out[channel] = a[channel] + (b[channel] - a[channel]) * t;
    }
    out
}

/// Bilinear interpolation of premultiplied texels inside one owned rectangle.
/// `xs`/`ys` are texel-index coordinates (integer values are texel centers);
/// both are clamped to `[x0, x1-1]`/`[y0, y1-1]`, never into a neighbor cell.
fn sample_bilinear(
    input: &[[f32; 4]],
    width: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    xs: f64,
    ys: f64,
) -> Option<[f64; 4]> {
    let tx = xs.clamp(x0 as f64, (x1 - 1) as f64);
    let ty = ys.clamp(y0 as f64, (y1 - 1) as f64);
    let ix0 = tx.floor() as usize;
    let iy0 = ty.floor() as usize;
    let fx = tx - ix0 as f64;
    let fy = ty - iy0 as f64;
    let ix1 = if ix0 + 1 < x1 { ix0 + 1 } else { ix0 };
    let iy1 = if iy0 + 1 < y1 { iy0 + 1 } else { iy0 };
    let p00 = premultiplied_f64(input[iy0 * width + ix0])?;
    let p10 = premultiplied_f64(input[iy0 * width + ix1])?;
    let p01 = premultiplied_f64(input[iy1 * width + ix0])?;
    let p11 = premultiplied_f64(input[iy1 * width + ix1])?;
    let top = lerp4(p00, p10, fx);
    let bottom = lerp4(p01, p11, fx);
    Some(lerp4(top, bottom, fy))
}

/// Samples premultiplied RGBA from the ball's own cell with `coloring`.
fn sample_texture(
    input: &[[f32; 4]],
    width: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    xs: f64,
    ys: f64,
    coloring: BallActionColoring,
) -> Option<[f64; 4]> {
    match coloring {
        BallActionColoring::Crisp => {
            let ix = (xs + 0.5).floor().clamp(x0 as f64, (x1 - 1) as f64) as usize;
            let iy = (ys + 0.5).floor().clamp(y0 as f64, (y1 - 1) as f64) as usize;
            premultiplied_f64(input[iy * width + ix])
        }
        BallActionColoring::Balanced => sample_bilinear(input, width, x0, x1, y0, y1, xs, ys),
        BallActionColoring::Smooth => {
            let mut acc = [0.0_f64; 4];
            for (dx, dy, weight) in SMOOTH_KERNEL {
                let tap = sample_bilinear(input, width, x0, x1, y0, y1, xs + dx, ys + dy)?;
                for channel in 0..4 {
                    acc[channel] += tap[channel] * weight;
                }
            }
            for value in &mut acc {
                *value *= 1.0 / 16.0;
            }
            Some(acc)
        }
    }
}

fn mean_luma(mean: [f32; 4]) -> f64 {
    let r = f64::from(mean[0]);
    let g = f64::from(mean[1]);
    let b = f64::from(mean[2]);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Hue and saturation in `[0, 1)`/`[0, 1]` of the straight cell-mean color.
/// Transparent, negative/zero-max or achromatic means give hue zero.
fn hsv_hue_saturation(mean: [f32; 4]) -> (f64, f64) {
    let alpha = f64::from(mean[3]);
    if alpha <= 0.0 {
        return (0.0, 0.0);
    }
    let r = (f64::from(mean[0]) / alpha).clamp(0.0, 1.0);
    let g = (f64::from(mean[1]) / alpha).clamp(0.0, 1.0);
    let b = (f64::from(mean[2]) / alpha).clamp(0.0, 1.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max <= 0.0 {
        return (0.0, 0.0);
    }
    let delta = max - min;
    let saturation = delta / max;
    if delta == 0.0 {
        return (0.0, saturation);
    }
    let sector = if max == r {
        (g - b) / delta
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    let mut hue = (sector / 6.0).rem_euclid(1.0);
    if hue >= 1.0 {
        hue = 0.0;
    }
    (hue, saturation)
}

/// Scalar `P` for one displace property, evaluated from the unfiltered mean.
fn displace_property_scalar(
    property: BallActionDisplaceProperty,
    mean: [f32; 4],
    anchor_x: f64,
    anchor_y: f64,
    width_f: f64,
    height_f: f64,
) -> f64 {
    match property {
        BallActionDisplaceProperty::Red => f64::from(mean[0]).clamp(0.0, 1.0),
        BallActionDisplaceProperty::Green => f64::from(mean[1]).clamp(0.0, 1.0),
        BallActionDisplaceProperty::Blue => f64::from(mean[2]).clamp(0.0, 1.0),
        BallActionDisplaceProperty::Brightness => mean_luma(mean).clamp(0.0, 1.0),
        BallActionDisplaceProperty::Alpha => f64::from(mean[3]).clamp(0.0, 1.0),
        BallActionDisplaceProperty::Hue => hsv_hue_saturation(mean).0,
        BallActionDisplaceProperty::Saturation => hsv_hue_saturation(mean).1,
        BallActionDisplaceProperty::HorizontalPosition => (anchor_x / width_f).clamp(0.0, 1.0),
        BallActionDisplaceProperty::VerticalPosition => (anchor_y / height_f).clamp(0.0, 1.0),
    }
}

/// Mean luma of a grid neighbor, or `None` when it is outside the grid or
/// owns no source pixels (the caller substitutes the current cell's mean).
#[allow(clippy::too_many_arguments)]
fn neighbour_luma(
    cell_means: &[[f32; 4]],
    columns: usize,
    rows: usize,
    i: usize,
    j: usize,
    pitch: f64,
    width: usize,
    height: usize,
) -> Option<f64> {
    if i >= columns || j >= rows {
        return None;
    }
    let (x0, x1) = cell_range(i, pitch, width);
    if x0 >= x1 {
        return None;
    }
    let (y0, y1) = cell_range(j, pitch, height);
    if y0 >= y1 {
        return None;
    }
    Some(mean_luma(cell_means[j * columns + i]))
}

/// Bounded twist driver `q` in `[-1, 1]` for one nonempty cell.
#[allow(clippy::too_many_arguments)]
fn twist_driver(
    property: BallActionTwistProperty,
    cell_means: &[[f32; 4]],
    columns: usize,
    rows: usize,
    i: usize,
    j: usize,
    mean: [f32; 4],
    anchor_x: f64,
    anchor_y: f64,
    pitch: f64,
    width: usize,
    height: usize,
) -> f64 {
    let width_f = width as f64;
    let height_f = height as f64;
    let xfrac = (anchor_x / width_f).clamp(0.0, 1.0);
    let yfrac = (anchor_y / height_f).clamp(0.0, 1.0);
    match property {
        BallActionTwistProperty::HorizontalPosition => (2.0 * xfrac - 1.0).clamp(-1.0, 1.0),
        BallActionTwistProperty::VerticalPosition => (2.0 * yfrac - 1.0).clamp(-1.0, 1.0),
        BallActionTwistProperty::RadiusFromCenter => {
            let center_x = width_f / 2.0;
            let center_y = height_f / 2.0;
            let denominator = center_x.hypot(center_y);
            ((anchor_x - center_x).hypot(anchor_y - center_y) / denominator).clamp(0.0, 1.0)
        }
        BallActionTwistProperty::Brightness => {
            (2.0 * mean_luma(mean).clamp(0.0, 1.0) - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::Red => {
            (2.0 * f64::from(mean[0]).clamp(0.0, 1.0) - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::Green => {
            (2.0 * f64::from(mean[1]).clamp(0.0, 1.0) - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::Blue => {
            (2.0 * f64::from(mean[2]).clamp(0.0, 1.0) - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::Alpha => {
            (2.0 * f64::from(mean[3]).clamp(0.0, 1.0) - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::Hue => (2.0 * hsv_hue_saturation(mean).0 - 1.0).clamp(-1.0, 1.0),
        BallActionTwistProperty::Saturation => {
            (2.0 * hsv_hue_saturation(mean).1 - 1.0).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::HorizontalLuminanceGradient => {
            let current = mean_luma(mean);
            let right = if i + 1 < columns {
                neighbour_luma(cell_means, columns, rows, i + 1, j, pitch, width, height)
                    .unwrap_or(current)
            } else {
                current
            };
            let left = if i > 0 {
                neighbour_luma(cell_means, columns, rows, i - 1, j, pitch, width, height)
                    .unwrap_or(current)
            } else {
                current
            };
            (right - left).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::VerticalLuminanceGradient => {
            let current = mean_luma(mean);
            let below = if j + 1 < rows {
                neighbour_luma(cell_means, columns, rows, i, j + 1, pitch, width, height)
                    .unwrap_or(current)
            } else {
                current
            };
            let above = if j > 0 {
                neighbour_luma(cell_means, columns, rows, i, j - 1, pitch, width, height)
                    .unwrap_or(current)
            } else {
                current
            };
            (below - above).clamp(-1.0, 1.0)
        }
        BallActionTwistProperty::SeededJitter => {
            let hash = noise_hash(i as u32, j as u32, BALL_ACTION_SALT_JITTER);
            let u = (hash >> 8) as f64 / 16_777_216.0;
            2.0 * u - 1.0
        }
    }
}

fn axis_vector(axis: BallActionRotationAxis) -> [f64; 3] {
    match axis {
        BallActionRotationAxis::XAxis => [1.0, 0.0, 0.0],
        BallActionRotationAxis::YAxis => [0.0, 1.0, 0.0],
        BallActionRotationAxis::ZAxis => [0.0, 0.0, 1.0],
        BallActionRotationAxis::XyDiagonal => [1.0, 1.0, 0.0],
        BallActionRotationAxis::XzDiagonal => [1.0, 0.0, 1.0],
        BallActionRotationAxis::YzDiagonal => [0.0, 1.0, 1.0],
        BallActionRotationAxis::XyzDiagonal => [1.0, 1.0, 1.0],
        BallActionRotationAxis::XyAntiDiagonal => [1.0, -1.0, 0.0],
        BallActionRotationAxis::XzAntiDiagonal => [1.0, 0.0, -1.0],
    }
}

fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / length, v[1] / length, v[2] / length]
}

/// Right-handed Rodrigues rotation about a unit axis by `degrees`.
fn rotation_matrix(axis: [f64; 3], degrees: f64) -> [[f64; 3]; 3] {
    let radians = degrees.rem_euclid(360.0).to_radians();
    let (sin, cos) = radians.sin_cos();
    let [x, y, z] = axis;
    let one_minus_cos = 1.0 - cos;
    [
        [
            cos + x * x * one_minus_cos,
            x * y * one_minus_cos - z * sin,
            x * z * one_minus_cos + y * sin,
        ],
        [
            y * x * one_minus_cos + z * sin,
            cos + y * y * one_minus_cos,
            y * z * one_minus_cos - x * sin,
        ],
        [
            z * x * one_minus_cos - y * sin,
            z * y * one_minus_cos + x * sin,
            cos + z * z * one_minus_cos,
        ],
    ]
}

fn hemisphere(dx: f64, dy: f64, radius: f64) -> [f64; 3] {
    let mut a = dx / radius;
    let mut b = dy / radius;
    let rho = a.hypot(b);
    if rho > 1.0 {
        a /= rho;
        b /= rho;
    }
    [a, -b, (1.0 - a * a - b * b).max(0.0).sqrt()]
}

/// A displaced center can lose its last bit when added to a large
/// anchor. Outside the disk, a point exactly on the displacement line
/// has a direction independent of that addition. Scale by the cell extent
/// before dividing so integral texture boundaries retain floor ownership.
fn radial_rim_texels(
    radial: [f64; 2],
    from_anchor: [f64; 2],
    from_disk: [f64; 2],
    radius_sq: f64,
    size: [f64; 2],
) -> Option<[f64; 2]> {
    let [dx, dy] = from_disk;
    if dx * dx + dy * dy < radius_sq {
        return None;
    }
    let [rx, ry] = radial;
    let [px, py] = from_anchor;
    let cross = rx * py;
    // Compare the product residuals as well as the rounded products.
    if cross != ry * px || rx.mul_add(py, -cross) != ry.mul_add(px, -cross) {
        return None;
    }
    let length = rx.hypot(ry);
    let projection = rx * dx + ry * dy;
    if length <= 1e-12 || projection == 0.0 {
        return None;
    }
    let sign = projection.signum();
    Some([
        size[0] * (length + sign * rx) / (2.0 * length),
        size[1] * (length + sign * ry) / (2.0 * length),
    ])
}

fn local_uv([a, y_up, z]: [f64; 3], orientation: [[f64; 3]; 3]) -> [f64; 2] {
    let component =
        |k: usize| orientation[0][k] * a + orientation[1][k] * y_up + orientation[2][k] * z;
    [
        (0.5 + 0.5 * component(0)).clamp(0.0, 1.0),
        (0.5 - 0.5 * component(1)).clamp(0.0, 1.0),
    ]
}

fn mat_mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0_f64; 3]; 3];
    for row in 0..3 {
        for column in 0..3 {
            out[row][column] =
                a[row][0] * b[0][column] + a[row][1] * b[1][column] + a[row][2] * b[2][column];
        }
    }
    out
}

fn clipped_bounds(center: f64, radius: f64, limit: usize) -> (usize, usize) {
    let limit_f = limit as f64;
    let start = (center - radius - 1.0).floor().clamp(0.0, limit_f);
    let end = (center + radius + 1.0).ceil().clamp(0.0, limit_f);
    (start as usize, end as usize)
}

fn render_ball_action<E>(
    input: &[[f32; 4]],
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &BallActionGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, BallActionControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if input.len() != total || output.len() != total {
        return Err(BallActionError::InvalidPixelBuffer.into());
    }

    let pitch = grade.grid_spacing.max(1.0);
    let columns = ((width as f64) / pitch).ceil() as usize;
    let rows = ((height as f64) / pitch).ceil() as usize;
    let cell_count = columns.checked_mul(rows).ok_or(BallActionError::ExtentOverflow)?;

    // The only effect-owned full-grid scratch: one f32 premultiplied mean per
    // cell, allocated with a checked fallible reservation.
    let mut cell_means: Vec<[f32; 4]> = Vec::new();
    if grade.needs_mean() {
        cell_means
            .try_reserve_exact(cell_count)
            .map_err(|_| BallActionError::AllocationFailed)?;
        cell_means.resize(cell_count, [0.0_f32; 4]);

        for j in 0..rows {
            checkpoint().map_err(BallActionControlledError::Checkpoint)?;
            let (y0, y1) = cell_range(j, pitch, height);
            if y0 >= y1 {
                continue;
            }
            for i in 0..columns {
                if i != 0 && i % 128 == 0 {
                    checkpoint().map_err(BallActionControlledError::Checkpoint)?;
                }
                let (x0, x1) = cell_range(i, pitch, width);
                if x0 >= x1 {
                    continue;
                }
                let mut sum = [0.0_f64; 4];
                for y in y0..y1 {
                    let row = y * width;
                    for x in x0..x1 {
                        let Some(sample) = premultiplied_f64(input[row + x]) else {
                            return Err(BallActionError::NonFiniteInput.into());
                        };
                        for channel in 0..4 {
                            sum[channel] += sample[channel];
                        }
                    }
                }
                let count = ((x1 - x0) * (y1 - y0)) as f64;
                let mut mean = [0.0_f32; 4];
                for channel in 0..4 {
                    mean[channel] = (sum[channel] / count) as f32;
                }
                cell_means[j * columns + i] = mean;
            }
        }
    } else {
        // No mean table is needed, but an invalid channel in an unsampled
        // cell (even behind zero coverage) still invalidates the input.
        for chunk in input.chunks(4096) {
            checkpoint().map_err(BallActionControlledError::Checkpoint)?;
            if !chunk.iter().flatten().all(|v| v.is_finite()) {
                return Err(BallActionError::NonFiniteInput.into());
            }
        }
    }

    // The output buffer is the premultiplied f32 accumulator itself.
    output.fill([0.0_f32; 4]);
    if grade.ball_size == 0.0 {
        return Ok(true);
    }

    let width_f = width as f64;
    let height_f = height as f64;
    let radius = pitch * grade.ball_size / 200.0;
    let radius_sq = radius * radius;
    let relief = grade.shading / 100.0;
    let relief_abs = relief.abs();
    let (light, half) = BallActionGrade::lighting();
    let axis_rotation = grade.orientation();
    let radial_nearest = grade.displace != 0.0
        && grade.scatter == 0.0
        && grade.coloring == BallActionColoring::Crisp
        && grade.twist_angle == 0.0
        && grade.rotation.rem_euclid(360.0) == 0.0;

    for j in 0..rows {
        checkpoint().map_err(BallActionControlledError::Checkpoint)?;
        let (y0, y1) = cell_range(j, pitch, height);
        if y0 >= y1 {
            continue;
        }
        for i in 0..columns {
            let (x0, x1) = cell_range(i, pitch, width);
            if x0 >= x1 {
                continue;
            }
            let cw = (x1 - x0) as f64;
            let ch = (y1 - y0) as f64;
            let anchor_x = (i as f64 + 0.5) * pitch;
            let anchor_y = (j as f64 + 0.5) * pitch;
            let mean = cell_means.get(j * columns + i).copied().unwrap_or_default();

            let mut center_x_ball = anchor_x;
            let mut center_y_ball = anchor_y;

            // Scatter: a signed pixel magnitude plus a direction angle (deg).
            let scatter = grade.scatter;
            if scatter != 0.0 {
                let angle_hash = noise_hash(i as u32, j as u32, BALL_ACTION_SALT_SCATTER_ANGLE);
                let radius_hash = noise_hash(i as u32, j as u32, BALL_ACTION_SALT_SCATTER_RADIUS);
                let u_angle = (angle_hash >> 8) as f64 / 16_777_216.0;
                let u_radius = (radius_hash >> 8) as f64 / 16_777_216.0;
                let motion = grade.scatter_motion.rem_euclid(360.0).to_radians();
                let theta = TAU * u_angle + motion + if scatter < 0.0 { PI } else { 0.0 };
                let rho = scatter.abs() * u_radius.sqrt();
                center_x_ball += rho * theta.cos();
                center_y_ball += rho * theta.sin();
            }

            // Displace: radial from the nominal anchor, driven by the mean.
            let displace = grade.displace;
            if displace != 0.0 {
                let scalar = displace_property_scalar(
                    grade.displace_property,
                    mean,
                    anchor_x,
                    anchor_y,
                    width_f,
                    height_f,
                );
                let radial_x = anchor_x - width_f * 0.5;
                let radial_y = anchor_y - height_f * 0.5;
                let radial_length = radial_x.hypot(radial_y);
                let (unit_x, unit_y) = if radial_length > 1e-12 {
                    (radial_x / radial_length, radial_y / radial_length)
                } else {
                    (1.0, 0.0)
                };
                let amount = displace * (2.0 * scalar - 1.0);
                center_x_ball += amount * unit_x;
                center_y_ball += amount * unit_y;
            }

            // Twist driver and combined orientation Q = R_axis(rotation) R_z(twist).
            let orientation = if grade.twist_angle == 0.0 || pitch == 1.0 {
                axis_rotation
            } else {
                let q = twist_driver(
                    grade.twist_property,
                    &cell_means,
                    columns,
                    rows,
                    i,
                    j,
                    mean,
                    anchor_x,
                    anchor_y,
                    pitch,
                    width,
                    height,
                );
                let beta = grade.twist_angle * q;
                let twist = rotation_matrix([0.0, 0.0, 1.0], beta);
                mat_mul(axis_rotation, twist)
            };

            let (x_start, x_end) = clipped_bounds(center_x_ball, radius, width);
            let (y_start, y_end) = clipped_bounds(center_y_ball, radius, height);
            if x_start >= x_end || y_start >= y_end {
                continue;
            }

            for y in y_start..y_end {
                checkpoint().map_err(BallActionControlledError::Checkpoint)?;
                let y_center = y as f64 + 0.5;
                for x in x_start..x_end {
                    let x_center = x as f64 + 0.5;
                    // 4x4 stratified geometric coverage, counted at sub-pixel
                    // centers; shading is evaluated only once at the center.
                    let mut hits = 0_u32;
                    for offset_y in SAMPLE_OFFSETS {
                        let dy = y as f64 + offset_y - center_y_ball;
                        for offset_x in SAMPLE_OFFSETS {
                            let dx = x as f64 + offset_x - center_x_ball;
                            if dx * dx + dy * dy <= radius_sq {
                                hits += 1;
                            }
                        }
                    }
                    if hits == 0 {
                        continue;
                    }
                    let coverage = f64::from(hits) / 16.0;

                    // Clamp the center sample into the unit disk.
                    let world =
                        hemisphere(x_center - center_x_ball, y_center - center_y_ball, radius);
                    let [a, y_up, z] = world;
                    let rim = if radial_nearest {
                        radial_rim_texels(
                            [anchor_x - width_f * 0.5, anchor_y - height_f * 0.5],
                            [x_center - anchor_x, y_center - anchor_y],
                            [x_center - center_x_ball, y_center - center_y_ball],
                            radius_sq,
                            [cw, ch],
                        )
                    } else {
                        None
                    };
                    let [tx, ty] = rim.unwrap_or_else(|| {
                        let [u, v] = local_uv(world, orientation);
                        [u * cw, v * ch]
                    });
                    let xs = x0 as f64 + tx - 0.5;
                    let ys = y0 as f64 + ty - 0.5;
                    let Some(sampled) =
                        sample_texture(input, width, x0, x1, y0, y1, xs, ys, grade.coloring)
                    else {
                        return Err(BallActionError::NonFiniteInput.into());
                    };

                    // World-fixed relief shading at this pixel center.
                    let normal_raw = [relief * a, relief * y_up, z];
                    let normal_length = (normal_raw[0] * normal_raw[0]
                        + normal_raw[1] * normal_raw[1]
                        + normal_raw[2] * normal_raw[2])
                        .sqrt();
                    let normal = if normal_length > 1e-12 {
                        [
                            normal_raw[0] / normal_length,
                            normal_raw[1] / normal_length,
                            normal_raw[2] / normal_length,
                        ]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    let diffuse =
                        (normal[0] * light[0] + normal[1] * light[1] + normal[2] * light[2])
                            .max(0.0);
                    let specular =
                        (normal[0] * half[0] + normal[1] * half[1] + normal[2] * half[2])
                            .max(0.0)
                            .powi(48);
                    let shade = (1.0 - relief_abs)
                        + relief_abs * (0.22 + 0.78 * diffuse)
                        + relief_abs * 0.35 * specular;

                    let contribution = [
                        sampled[0] * shade * coverage,
                        sampled[1] * shade * coverage,
                        sampled[2] * shade * coverage,
                        sampled[3] * coverage,
                    ];
                    let index = y * width + x;
                    let previous = output[index];
                    let mut composited = [0.0_f32; 4];
                    for channel in 0..4 {
                        let value = f64::from(previous[channel]) * (1.0 - contribution[3])
                            + contribution[channel];
                        if !value.is_finite() {
                            return Err(BallActionError::NonFiniteOutput.into());
                        }
                        let rounded = value as f32;
                        if !rounded.is_finite() {
                            return Err(BallActionError::NonFiniteOutput.into());
                        }
                        composited[channel] = if rounded == 0.0 { 0.0 } else { rounded };
                    }
                    output[index] = composited;
                }
            }
        }
    }

    // Finalize once, in place: premultiplied accumulator to straight RGBA.
    for (index, pixel) in output.iter_mut().enumerate() {
        if index % 4096 == 0 {
            checkpoint().map_err(BallActionControlledError::Checkpoint)?;
        }
        let accumulated_alpha = f64::from(pixel[3]);
        if accumulated_alpha.is_nan() {
            return Err(BallActionError::NonFiniteOutput.into());
        }
        if accumulated_alpha <= 0.0 {
            *pixel = [0.0_f32; 4];
            continue;
        }
        let cut_alpha = accumulated_alpha.min(1.0);
        let alpha_f32 = cut_alpha as f32;
        if !alpha_f32.is_finite() || alpha_f32 <= 0.0 {
            return Err(BallActionError::NonFiniteOutput.into());
        }
        let mut finalized = [0.0_f32; 4];
        for channel in 0..3 {
            let value = f64::from(pixel[channel]) / cut_alpha;
            if !value.is_finite() {
                return Err(BallActionError::NonFiniteOutput.into());
            }
            let rounded = value as f32;
            if !rounded.is_finite() {
                return Err(BallActionError::NonFiniteOutput.into());
            }
            finalized[channel] = if rounded == 0.0 { 0.0 } else { rounded };
        }
        finalized[3] = alpha_f32;
        *pixel = finalized;
    }
    Ok(true)
}

/// Applies Ball Action to one full-frame CPU Float32 image (`builtin.ball_action`).
///
/// `input` and `output` hold `width * height` RGBA rows in row-major order.
/// Empty extents are a valid no-op returning `false`; every nonempty valid call
/// rebuilds the output and returns `true`.
///
/// # Errors
///
/// Returns [`BallActionError`] on a mismatched buffer, an overflowing extent,
/// a failed cell-table allocation, or a non-finite source or result.
pub fn ball_action_frame_f32(
    input: &[[f32; 4]],
    output: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &BallActionGrade,
) -> Result<bool, BallActionError> {
    match render_ball_action(input, output, width, height, grade, &mut || {
        Ok::<(), Infallible>(())
    }) {
        Ok(changed) => Ok(changed),
        Err(BallActionControlledError::BallAction(error)) => Err(error),
        Err(BallActionControlledError::Checkpoint(never)) => match never {},
    }
}

/// Cancellable in-place adapter for the full-frame CPU dispatcher.
///
/// The input stays borrowed until the private accumulator is finalized.
pub(crate) fn apply_ball_action_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &BallActionGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, BallActionControlledError<E>> {
    if width == 0 || height == 0 {
        return Ok(false);
    }
    let total = frame_pixel_count(width, height)?;
    if pixels.len() != total {
        return Err(BallActionError::InvalidPixelBuffer.into());
    }
    let mut output: Vec<[f32; 4]> = Vec::new();
    output.try_reserve_exact(total).map_err(|_| BallActionError::AllocationFailed)?;
    output.resize(total, [0.0_f32; 4]);
    let changed = render_ball_action(pixels, &mut output, width, height, grade, checkpoint)?;
    checkpoint().map_err(BallActionControlledError::Checkpoint)?;
    pixels.copy_from_slice(&output);
    Ok(changed)
}

#[cfg(test)]
#[path = "ball_action_tests.rs"]
mod tests;
