//! Full-frame Float32 Paint Bucket (`builtin.paint_bucket`, GEN-12).
//!
//! CPU grows a four-connected component from the seed. The device constructs
//! the equivalent partition by joining adjacent tiles. Global alpha selection
//! bypasses connectivity on both backends.
//!
//! # Project-editorial choices
//!
//! The workbook gives names, ranges, defaults and numeric codes. It is *not*
//! a recovered option menu:
//!
//! * Selectors 1–5 inspect RGBA, RGB, transparency, opacity and the global
//!   alpha class. Code 6 inspects luminance and ignores source alpha.
//! * The workbook has 23 numeric blend codes with default 2. Code 1 is Fill
//!   Only and code 2 is Normal; the remaining codes are this project's
//!   documented editorial catalogue drawn from the existing standard blend
//!   modes. The list is deliberately stable and is not a claim about a host
//!   menu. Standard-mode RGB arithmetic is shared with the existing blend
//!   helper; the straight-alpha composition below is Paint Bucket specific.
//! * `context` is the only numeric amount available for Stroke codes 2–5, so
//!   it is the Feather sigma / Spread / Choke / inward Stroke radius in pixels;
//!   it is ignored by Antialias. `invert_fill` stays a numeric 0..1 value and
//!   is enabled at values >= 0.5.
//!
//! All arithmetic uses straight (unpremultiplied) RGBA f32 samples. Source
//! values are only clamped and quantized for selector comparisons; painted
//! output uses the ordinary working-space arithmetic of the project.

use std::hash::{Hash, Hasher};

use mondrian_core::BlendMode;

/// Default authored fill point, in pixel coordinates.
pub const PAINT_BUCKET_DEFAULT_FILL_POINT: [f32; 2] = [128.0, 128.0];
/// Lowest authored fill-selector code.
pub const PAINT_BUCKET_MIN_FILL_SELECTOR: u8 = 1;
/// Highest authored fill-selector code (1..=6).
pub const PAINT_BUCKET_MAX_FILL_SELECTOR: u8 = 6;
/// Default fill-selector code.
pub const PAINT_BUCKET_DEFAULT_FILL_SELECTOR: u8 = 1;
/// Lowest authored tolerance, in 8-bit code values.
pub const PAINT_BUCKET_MIN_TOLERANCE: f32 = 0.0;
/// Highest authored tolerance, in 8-bit code values.
pub const PAINT_BUCKET_MAX_TOLERANCE: f32 = 255.0;
/// Default authored tolerance.
pub const PAINT_BUCKET_DEFAULT_TOLERANCE: f32 = 50.0;
/// Lowest authored view-preview strength.
pub const PAINT_BUCKET_MIN_VIEW_THRESHOLD: f32 = 0.0;
/// Highest authored view-preview strength.
pub const PAINT_BUCKET_MAX_VIEW_THRESHOLD: f32 = 1.0;
/// Default authored view-preview strength.
pub const PAINT_BUCKET_DEFAULT_VIEW_THRESHOLD: f32 = 0.0;
/// Lowest authored stroke code.
pub const PAINT_BUCKET_MIN_STROKE: u8 = 1;
/// Highest authored stroke code (1..=5).
pub const PAINT_BUCKET_MAX_STROKE: u8 = 5;
/// Default stroke code.
pub const PAINT_BUCKET_DEFAULT_STROKE: u8 = 1;
/// Lowest authored context / stroke-radius amount, in pixels.
pub const PAINT_BUCKET_MIN_CONTEXT: f32 = 0.0;
/// Highest authored context / stroke-radius amount, in pixels.
pub const PAINT_BUCKET_MAX_CONTEXT: f32 = 40.0;
/// Default authored context amount.
pub const PAINT_BUCKET_DEFAULT_CONTEXT: f32 = 3.0;
/// Lowest authored invert-fill value.
pub const PAINT_BUCKET_MIN_INVERT_FILL: f32 = 0.0;
/// Highest authored invert-fill value.
pub const PAINT_BUCKET_MAX_INVERT_FILL: f32 = 1.0;
/// Default authored invert-fill value (disabled).
pub const PAINT_BUCKET_DEFAULT_INVERT_FILL: f32 = 0.0;
/// The numeric invert-fill value at which inversion is enabled.
pub const PAINT_BUCKET_INVERT_FILL_ENABLED_AT: f32 = 0.5;
/// Default authored fill color (opaque red), in straight RGBA.
pub const PAINT_BUCKET_DEFAULT_COLOR: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
/// Lowest authored opacity percentage.
pub const PAINT_BUCKET_MIN_OPACITY: f32 = 0.0;
/// Highest authored opacity percentage.
pub const PAINT_BUCKET_MAX_OPACITY: f32 = 100.0;
/// Default authored opacity percentage.
pub const PAINT_BUCKET_DEFAULT_OPACITY: f32 = 100.0;
/// Lowest authored blend-mode code.
pub const PAINT_BUCKET_MIN_BLEND_MODE: u8 = 1;
/// Highest authored blend-mode code (1..=23).
pub const PAINT_BUCKET_MAX_BLEND_MODE: u8 = 23;
/// Default authored blend-mode code (Normal).
pub const PAINT_BUCKET_DEFAULT_BLEND_MODE: u8 = 2;

/// One bilingual option label: numeric code, Chinese label, English label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintBucketOption {
    /// The stable numeric schema code.
    pub code: u8,
    /// Chinese label shown in localized UI/schema metadata.
    pub zh: &'static str,
    /// English label shown in localized UI/schema metadata.
    pub en: &'static str,
}

/// Fill-selector codes in authoritative schema order (6 = project extension).
pub const PAINT_BUCKET_FILL_SELECTOR_OPTIONS: [PaintBucketOption; 6] = [
    PaintBucketOption {
        code: 1, zh: "颜色和 Alpha", en: "Color & Alpha"
    },
    PaintBucketOption { code: 2, zh: "仅 RGB", en: "RGB Only" },
    PaintBucketOption { code: 3, zh: "透明度", en: "Transparency" },
    PaintBucketOption { code: 4, zh: "不透明度", en: "Opacity" },
    PaintBucketOption {
        code: 5,
        zh: "全图 Alpha 类别",
        en: "Global Alpha Class",
    },
    PaintBucketOption {
        code: 6,
        zh: "亮度（项目扩展）",
        en: "Luminance (Project Extension)",
    },
];

/// Stroke codes in authoritative schema order.
pub const PAINT_BUCKET_STROKE_OPTIONS: [PaintBucketOption; 5] = [
    PaintBucketOption { code: 1, zh: "抗锯齿", en: "Antialias" },
    PaintBucketOption { code: 2, zh: "羽化", en: "Feather" },
    PaintBucketOption { code: 3, zh: "扩展", en: "Spread" },
    PaintBucketOption { code: 4, zh: "收缩", en: "Choke" },
    PaintBucketOption { code: 5, zh: "内描边", en: "Inner Stroke" },
];

/// Blend codes 1..=23: the project's documented editorial catalogue.
pub const PAINT_BUCKET_BLEND_MODE_OPTIONS: [PaintBucketOption; 23] = [
    PaintBucketOption { code: 1, zh: "仅填充", en: "Fill Only" },
    PaintBucketOption { code: 2, zh: "正常", en: "Normal" },
    PaintBucketOption { code: 3, zh: "溶解", en: "Dissolve" },
    PaintBucketOption { code: 4, zh: "正片叠底", en: "Multiply" },
    PaintBucketOption { code: 5, zh: "滤色", en: "Screen" },
    PaintBucketOption { code: 6, zh: "叠加", en: "Overlay" },
    PaintBucketOption { code: 7, zh: "变暗", en: "Darken" },
    PaintBucketOption { code: 8, zh: "变亮", en: "Lighten" },
    PaintBucketOption { code: 9, zh: "颜色减淡", en: "Color Dodge" },
    PaintBucketOption { code: 10, zh: "颜色加深", en: "Color Burn" },
    PaintBucketOption { code: 11, zh: "强光", en: "Hard Light" },
    PaintBucketOption { code: 12, zh: "柔光", en: "Soft Light" },
    PaintBucketOption { code: 13, zh: "差值", en: "Difference" },
    PaintBucketOption { code: 14, zh: "排除", en: "Exclusion" },
    PaintBucketOption { code: 15, zh: "相减", en: "Subtract" },
    PaintBucketOption { code: 16, zh: "线性加深", en: "Linear Burn" },
    PaintBucketOption { code: 17, zh: "线性减淡", en: "Linear Dodge" },
    PaintBucketOption { code: 18, zh: "亮光", en: "Vivid Light" },
    PaintBucketOption { code: 19, zh: "线性光", en: "Linear Light" },
    PaintBucketOption { code: 20, zh: "点光", en: "Pin Light" },
    PaintBucketOption { code: 21, zh: "强混合", en: "Hard Mix" },
    PaintBucketOption { code: 22, zh: "色相", en: "Hue" },
    PaintBucketOption { code: 23, zh: "明度", en: "Luminosity" },
];

/// Pixels between cancellation checkpoints in flat scans.
const CHECKPOINT_STRIDE: usize = 16_384;
/// Queue items between cancellation checkpoints during the flood fill.
const FLOOD_CHECKPOINT_STRIDE: usize = 4_096;
/// The largest extent whose linear pixel index fits the `u32` queue.
const MAX_LINEAR_PIXELS: u64 = u32::MAX as u64;

/// Why a [`PaintBucketGrade`] or its execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PaintBucketError {
    /// A named authored field is not finite.
    #[error("paint bucket {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("paint bucket {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// A numeric option code is outside the codes offered by the schema.
    #[error("paint bucket {field} code {code} is not offered by the schema")]
    InvalidOption {
        /// The parameter whose code was rejected.
        field: &'static str,
        /// The rejected numeric code.
        code: u8,
    },
    /// The supplied pixel slice does not have exactly `width * height` samples.
    #[error("paint bucket pixel buffer does not match the frame extent")]
    InvalidPixelBuffer,
    /// The frame extent's linear pixel count does not fit the queue index.
    #[error("paint bucket frame extent overflows the addressable pixel count")]
    ExtentOverflow,
}

/// Authorable parameters of one `builtin.paint_bucket` node.
///
/// The fields are kept private so every instance has passed [`Self::new`]'s
/// finite/inclusive-range/code validation. Execution never clamps authored
/// state; it only folds harmless floating-point rounding at its boundaries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintBucketGrade {
    fill_point: [f32; 2],
    fill_selector: u8,
    tolerance: f32,
    view_threshold: f32,
    stroke: u8,
    context: f32,
    invert_fill: f32,
    color: [f32; 4],
    opacity: f32,
    blend_mode: u8,
}

fn validate_finite(value: f32, field: &'static str) -> Result<f32, PaintBucketError> {
    if !value.is_finite() {
        return Err(PaintBucketError::NonFinite(field));
    }
    // Keep negative zero from producing a different content signature or
    // equality bucket than positive zero.
    Ok(if value == 0.0 { 0.0 } else { value })
}

fn validate_field(
    value: f32,
    field: &'static str,
    min: f32,
    max: f32,
) -> Result<f32, PaintBucketError> {
    let value = validate_finite(value, field)?;
    if !(min..=max).contains(&value) {
        return Err(PaintBucketError::OutOfRange(field));
    }
    Ok(value)
}

impl PaintBucketGrade {
    /// Builds a grade from the ten workbook parameters in authoritative order.
    ///
    /// Validation rejects non-finite values, scalar values outside their
    /// inclusive authored range and unknown numeric option codes. The fill
    /// point coordinates and fill color components are only required to be
    /// finite here; they are unrestricted authored values.
    ///
    /// # Errors
    ///
    /// Returns [`PaintBucketError`] describing the first invalid field.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        fill_point: [f32; 2],
        fill_selector: u8,
        tolerance: f32,
        view_threshold: f32,
        stroke: u8,
        context: f32,
        invert_fill: f32,
        color: [f32; 4],
        opacity: f32,
        blend_mode: u8,
    ) -> Result<Self, PaintBucketError> {
        let fill_point = [
            validate_finite(fill_point[0], "fill_point")?,
            validate_finite(fill_point[1], "fill_point")?,
        ];
        if !(PAINT_BUCKET_MIN_FILL_SELECTOR..=PAINT_BUCKET_MAX_FILL_SELECTOR)
            .contains(&fill_selector)
        {
            return Err(PaintBucketError::InvalidOption {
                field: "fill_selector",
                code: fill_selector,
            });
        }
        let tolerance = validate_field(
            tolerance,
            "tolerance",
            PAINT_BUCKET_MIN_TOLERANCE,
            PAINT_BUCKET_MAX_TOLERANCE,
        )?;
        let view_threshold = validate_field(
            view_threshold,
            "view_threshold",
            PAINT_BUCKET_MIN_VIEW_THRESHOLD,
            PAINT_BUCKET_MAX_VIEW_THRESHOLD,
        )?;
        if !(PAINT_BUCKET_MIN_STROKE..=PAINT_BUCKET_MAX_STROKE).contains(&stroke) {
            return Err(PaintBucketError::InvalidOption { field: "stroke", code: stroke });
        }
        let context = validate_field(
            context,
            "context",
            PAINT_BUCKET_MIN_CONTEXT,
            PAINT_BUCKET_MAX_CONTEXT,
        )?;
        let invert_fill = validate_field(
            invert_fill,
            "invert_fill",
            PAINT_BUCKET_MIN_INVERT_FILL,
            PAINT_BUCKET_MAX_INVERT_FILL,
        )?;
        let color = [
            validate_finite(color[0], "color")?,
            validate_finite(color[1], "color")?,
            validate_finite(color[2], "color")?,
            validate_finite(color[3], "color")?,
        ];
        let opacity = validate_field(
            opacity,
            "opacity",
            PAINT_BUCKET_MIN_OPACITY,
            PAINT_BUCKET_MAX_OPACITY,
        )?;
        if !(PAINT_BUCKET_MIN_BLEND_MODE..=PAINT_BUCKET_MAX_BLEND_MODE).contains(&blend_mode) {
            return Err(PaintBucketError::InvalidOption { field: "blend_mode", code: blend_mode });
        }
        Ok(Self {
            fill_point,
            fill_selector,
            tolerance,
            view_threshold,
            stroke,
            context,
            invert_fill,
            color,
            opacity,
            blend_mode,
        })
    }

    /// The layer-local seed point, whose pixel origin is at `(0,0)`.
    #[must_use]
    pub const fn fill_point(self) -> [f32; 2] {
        self.fill_point
    }

    /// The fill-selector code (1..=6).
    #[must_use]
    pub const fn fill_selector(self) -> u8 {
        self.fill_selector
    }

    /// The tolerance in 8-bit code units (0..=255).
    #[must_use]
    pub const fn tolerance(self) -> f32 {
        self.tolerance
    }

    /// The preview diagnostic opacity (0..=1).
    #[must_use]
    pub const fn view_threshold(self) -> f32 {
        self.view_threshold
    }

    /// The shape/stroke code (1..=5).
    #[must_use]
    pub const fn stroke(self) -> u8 {
        self.stroke
    }

    /// The Feather/Spread/Choke/Stroke amount in pixels (0..=40).
    #[must_use]
    pub const fn context(self) -> f32 {
        self.context
    }

    /// The numeric invert-fill value (0..=1).
    #[must_use]
    pub const fn invert_fill(self) -> f32 {
        self.invert_fill
    }

    /// The straight-alpha fill color.
    #[must_use]
    pub const fn color(self) -> [f32; 4] {
        self.color
    }

    /// The fill opacity in percent (0..=100).
    #[must_use]
    pub const fn opacity(self) -> f32 {
        self.opacity
    }

    /// The blend-mode code (1..=23).
    #[must_use]
    pub const fn blend_mode(self) -> u8 {
        self.blend_mode
    }

    /// A valid seed needs no connectivity search for the global alpha
    /// class or when every 8-bit candidate necessarily matches.
    #[must_use]
    pub fn has_global_selection(self) -> bool {
        self.fill_selector == 5 || self.tolerance.round() == PAINT_BUCKET_MAX_TOLERANCE
    }

    /// Linear seed shared with the device planner. Out-of-frame points
    /// contribute only to the threshold preview.
    #[must_use]
    pub fn seed_index(self, width: u32, height: u32) -> Option<u32> {
        let len = width.checked_mul(height)?;
        seed_index(width as usize, height as usize, self.fill_point)
            .and_then(|i| u32::try_from(i).ok())
            .filter(|i| *i < len)
    }

    /// Radius of the selected shaping kernel on each axis.
    #[must_use]
    pub fn stroke_radius(self) -> u32 {
        match self.stroke {
            1 => 1,
            2 => self.context.ceil() as u32,
            _ => self.context as u32,
        }
    }

    /// Frame constants followed by the scalar kernel's exact Gaussian taps.
    /// The caller maps the project blend mode to the compositor's device id.
    #[must_use]
    pub fn gpu_controls(self, seed: Option<u32>, blend_id: u32) -> [[u32; 4]; 25] {
        let n = Normalized::from_grade(&self);
        let mut words = [[0; 4]; 25];
        words[0] = [
            seed.unwrap_or(u32::MAX),
            n.fill_selector.into(),
            n.tolerance as u32,
            n.stroke.into(),
        ];
        words[1] = [
            self.stroke_radius(),
            u32::from(n.invert),
            n.blend_mode.into(),
            blend_id,
        ];
        words[2] = [
            n.view_threshold.to_bits(),
            n.opacity.to_bits(),
            u32::from(self.has_global_selection()),
            0,
        ];
        words[3] = n.color.map(f32::to_bits);
        if n.stroke == 2 && n.context > 0. {
            for (i, weight) in gaussian_weights(n.context).iter().enumerate() {
                words[4 + i / 4][i % 4] = weight.to_bits();
            }
        }
        words
    }

    /// Hashes the full authored grade identity.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.fill_point[0].to_bits().hash(state);
        self.fill_point[1].to_bits().hash(state);
        self.fill_selector.hash(state);
        self.tolerance.to_bits().hash(state);
        self.view_threshold.to_bits().hash(state);
        self.stroke.hash(state);
        self.context.to_bits().hash(state);
        self.invert_fill.to_bits().hash(state);
        for component in self.color {
            component.to_bits().hash(state);
        }
        self.opacity.to_bits().hash(state);
        self.blend_mode.hash(state);
    }
}

impl Default for PaintBucketGrade {
    fn default() -> Self {
        Self {
            fill_point: PAINT_BUCKET_DEFAULT_FILL_POINT,
            fill_selector: PAINT_BUCKET_DEFAULT_FILL_SELECTOR,
            tolerance: PAINT_BUCKET_DEFAULT_TOLERANCE,
            view_threshold: PAINT_BUCKET_DEFAULT_VIEW_THRESHOLD,
            stroke: PAINT_BUCKET_DEFAULT_STROKE,
            context: PAINT_BUCKET_DEFAULT_CONTEXT,
            invert_fill: PAINT_BUCKET_DEFAULT_INVERT_FILL,
            color: PAINT_BUCKET_DEFAULT_COLOR,
            opacity: PAINT_BUCKET_DEFAULT_OPACITY,
            blend_mode: PAINT_BUCKET_DEFAULT_BLEND_MODE,
        }
    }
}

impl Hash for PaintBucketGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

/// Error from the cancellable Paint Bucket adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum PaintBucketControlledError<E> {
    /// Domain or frame validation failed before any pixel was changed.
    PaintBucket(PaintBucketError),
    /// The caller's cancellation checkpoint returned an error.
    Checkpoint(E),
}

impl<E> From<PaintBucketError> for PaintBucketControlledError<E> {
    fn from(error: PaintBucketError) -> Self {
        Self::PaintBucket(error)
    }
}

/// Normalized execution values for one validated grade.
#[derive(Clone, Copy)]
struct Normalized {
    fill_point: [f32; 2],
    fill_selector: u8,
    tolerance: i32,
    view_threshold: f32,
    stroke: u8,
    context: f32,
    invert: bool,
    color: [f32; 4],
    opacity: f32,
    blend_mode: u8,
}

impl Normalized {
    /// Folds harmless float rounding and clamps the documented boundaries.
    ///
    /// Authored state is already validated by [`PaintBucketGrade::new`], so
    /// these clamps only fold floating-point drift at inclusive boundaries.
    fn from_grade(grade: &PaintBucketGrade) -> Self {
        let round_code =
            |value: f32, min: f32, max: f32| -> i32 { value.clamp(min, max).round() as i32 };
        Self {
            fill_point: grade.fill_point,
            fill_selector: grade.fill_selector.clamp(
                PAINT_BUCKET_MIN_FILL_SELECTOR,
                PAINT_BUCKET_MAX_FILL_SELECTOR,
            ),
            tolerance: round_code(
                grade.tolerance,
                PAINT_BUCKET_MIN_TOLERANCE,
                PAINT_BUCKET_MAX_TOLERANCE,
            ),
            view_threshold: grade.view_threshold.clamp(0.0, 1.0),
            stroke: grade.stroke.clamp(PAINT_BUCKET_MIN_STROKE, PAINT_BUCKET_MAX_STROKE),
            context: grade.context.clamp(PAINT_BUCKET_MIN_CONTEXT, PAINT_BUCKET_MAX_CONTEXT),
            invert: grade.invert_fill >= PAINT_BUCKET_INVERT_FILL_ENABLED_AT,
            color: [
                grade.color[0].clamp(0.0, 1.0),
                grade.color[1].clamp(0.0, 1.0),
                grade.color[2].clamp(0.0, 1.0),
                grade.color[3].clamp(0.0, 1.0),
            ],
            opacity: (grade.opacity / 100.0).clamp(0.0, 1.0),
            blend_mode: grade
                .blend_mode
                .clamp(PAINT_BUCKET_MIN_BLEND_MODE, PAINT_BUCKET_MAX_BLEND_MODE),
        }
    }
}

/// Parses a canonical schema enum key (`"1"`.., never `"01"`/`"+1"`) into a code.
fn option_code_from_key(key: &str, min: u8, max: u8) -> Option<u8> {
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse::<u8>().ok().filter(|code| (min..=max).contains(code))
}

/// Parses a schema fill-selector key, returning its numeric code when valid.
#[must_use]
pub fn paint_bucket_fill_selector_from_key(key: &str) -> Option<u8> {
    option_code_from_key(
        key,
        PAINT_BUCKET_MIN_FILL_SELECTOR,
        PAINT_BUCKET_MAX_FILL_SELECTOR,
    )
}

/// Parses a schema stroke key, returning its numeric code when valid.
#[must_use]
pub fn paint_bucket_stroke_from_key(key: &str) -> Option<u8> {
    option_code_from_key(key, PAINT_BUCKET_MIN_STROKE, PAINT_BUCKET_MAX_STROKE)
}

/// Parses a schema blend-mode key, returning its numeric code when valid.
#[must_use]
pub fn paint_bucket_blend_mode_from_key(key: &str) -> Option<u8> {
    option_code_from_key(
        key,
        PAINT_BUCKET_MIN_BLEND_MODE,
        PAINT_BUCKET_MAX_BLEND_MODE,
    )
}

/// Maps a standard blend code (2..=23) onto the core blend enum.
///
/// Code 1 is Fill Only and has no core [`BlendMode`] value.
#[must_use]
pub fn paint_bucket_core_blend_mode(code: u8) -> Option<BlendMode> {
    Some(match code {
        2 => BlendMode::Normal,
        3 => BlendMode::Dissolve,
        4 => BlendMode::Multiply,
        5 => BlendMode::Screen,
        6 => BlendMode::Overlay,
        7 => BlendMode::Darken,
        8 => BlendMode::Lighten,
        9 => BlendMode::ColorDodge,
        10 => BlendMode::ColorBurn,
        11 => BlendMode::HardLight,
        12 => BlendMode::SoftLight,
        13 => BlendMode::Difference,
        14 => BlendMode::Exclusion,
        15 => BlendMode::Subtract,
        16 => BlendMode::LinearBurn,
        17 => BlendMode::LinearDodge,
        18 => BlendMode::VividLight,
        19 => BlendMode::LinearLight,
        20 => BlendMode::PinLight,
        21 => BlendMode::HardMix,
        22 => BlendMode::Hue,
        23 => BlendMode::Luminosity,
        _ => return None,
    })
}

/// The single RGB blend mapping for the project's 23-code catalogue.
///
/// Codes 1 (Fill Only), 2 (Normal) and 3 (Dissolve) select the fill RGB;
/// Dissolve's coverage dithering happens in the composition step. All other
/// codes delegate to the existing standard blend arithmetic. Alpha is handled
/// separately by the straight-alpha composition, never by the alpha-over
/// helper.
#[must_use]
pub fn paint_bucket_blend_rgb(mode: u8, source_rgb: [f32; 3], fill_rgb: [f32; 3]) -> [f32; 3] {
    match paint_bucket_core_blend_mode(mode) {
        Some(core) if mode != 3 => crate::adjustment::blend_mode_rgb(core, source_rgb, fill_rgb),
        // Fill Only ignores the destination colour. Normal and Dissolve select
        // the fill colour here; their coverage semantics are applied later.
        _ => fill_rgb,
    }
}

/// Quantizes one straight sample to its 8-bit selector code.
#[inline]
fn quantize(value: f32) -> u8 {
    let clamped = if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    };
    (clamped * 255.0).round() as u8
}

/// Quantized RGBA codes for a source pixel.
#[inline]
fn quantized_channels(pixel: [f32; 4]) -> [i32; 4] {
    [
        i32::from(quantize(pixel[0])),
        i32::from(quantize(pixel[1])),
        i32::from(quantize(pixel[2])),
        i32::from(quantize(pixel[3])),
    ]
}

/// Quantized display-luma code for a source pixel.
#[inline]
fn quantized_luma(pixel: [f32; 4]) -> i32 {
    let clamp_unit = |value: f32| {
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        }
    };
    let luma = 0.2126 * clamp_unit(pixel[0])
        + 0.7152 * clamp_unit(pixel[1])
        + 0.0722 * clamp_unit(pixel[2]);
    i32::from(quantize(luma))
}

/// A compact bitset region over the frame's linear pixel indices.
struct BitRegion {
    words: Vec<u64>,
    len: usize,
}

impl BitRegion {
    fn new(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(64)], len }
    }

    #[inline]
    fn get(&self, index: usize) -> bool {
        debug_assert!(index < self.len);
        (self.words[index >> 6] >> (index & 63)) & 1 != 0
    }

    #[inline]
    fn set(&mut self, index: usize) {
        debug_assert!(index < self.len);
        self.words[index >> 6] |= 1_u64 << (index & 63);
    }
}

/// Computes the linear seed index, or `None` when the seed is out of bounds.
fn seed_index(width: usize, height: usize, fill_point: [f32; 2]) -> Option<usize> {
    let x = fill_point[0].floor();
    let y = fill_point[1].floor();
    // Compare in f64: widths beyond 2^24 still convert without the f32
    // precision loss that could wrap a large seed back inside the frame.
    if f64::from(x) < 0.0
        || f64::from(y) < 0.0
        || f64::from(x) >= width as f64
        || f64::from(y) >= height as f64
    {
        return None;
    }
    Some(y as usize * width + x as usize)
}

/// Builds the binary selector region without modifying any pixel.
fn build_region<E>(
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
    normalized: &Normalized,
    seed: usize,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<BitRegion, PaintBucketControlledError<E>> {
    let mut region = BitRegion::new(pixels.len());
    let tolerance = normalized.tolerance;
    // All channel codes lie in [0,255]. At full tolerance the seed and
    // every pixel pass every selector, even at an alpha-class boundary.
    if tolerance == 255 {
        invert_region(&mut region, checkpoint)?;
        return Ok(region);
    }
    let selector = normalized.fill_selector;
    let seed_pixel = pixels[seed];
    let seed_codes = quantized_channels(seed_pixel);
    let seed_luma = quantized_luma(seed_pixel);

    if selector == 5 {
        // Alpha Channel fills a global class: connectivity is intentionally
        // ignored, including disconnected matching islands.
        let transparent = seed_codes[3] <= tolerance;
        let opaque = !transparent && seed_codes[3] >= 255 - tolerance;
        if !transparent && !opaque {
            return Ok(region);
        }
        for (chunk_index, chunk) in pixels.chunks(CHECKPOINT_STRIDE).enumerate() {
            checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
            let base = chunk_index * CHECKPOINT_STRIDE;
            for (offset, pixel) in chunk.iter().enumerate() {
                let alpha = i32::from(quantize(pixel[3]));
                let member = if transparent {
                    alpha <= tolerance
                } else {
                    alpha >= 255 - tolerance
                };
                if member {
                    region.set(base + offset);
                }
            }
        }
        return Ok(region);
    }

    let seed_matches = match selector {
        3 => seed_codes[3] <= tolerance,
        4 => seed_codes[3] >= 255 - tolerance,
        // Color & Alpha, Straight Color and Luminance are reflexive.
        _ => true,
    };
    if !seed_matches {
        return Ok(region);
    }

    let matches = |pixel: [f32; 4]| -> bool {
        match selector {
            1 => {
                let codes = quantized_channels(pixel);
                (0..4).all(|channel| (codes[channel] - seed_codes[channel]).abs() <= tolerance)
            }
            2 => {
                let codes = quantized_channels(pixel);
                (0..3).all(|channel| (codes[channel] - seed_codes[channel]).abs() <= tolerance)
            }
            3 => i32::from(quantize(pixel[3])) <= tolerance,
            4 => i32::from(quantize(pixel[3])) >= 255 - tolerance,
            6 => (quantized_luma(pixel) - seed_luma).abs() <= tolerance,
            _ => false,
        }
    };

    // A breadth-first frontier need not retain every previously filled
    // pixel. Mark on enqueue so each index can enter the deque only once.
    let mut queue = std::collections::VecDeque::with_capacity(pixels.len().min(64));
    region.set(seed);
    queue.push_back(seed as u32);
    let mut head = 0_usize;
    while let Some(index) = queue.pop_front() {
        if head.is_multiple_of(FLOOD_CHECKPOINT_STRIDE) {
            checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
        }
        let index = index as usize;
        head += 1;
        let x = index % width;
        let y = index / width;
        let mut visit = |neighbor: usize| {
            if !region.get(neighbor) && matches(pixels[neighbor]) {
                region.set(neighbor);
                queue.push_back(neighbor as u32);
            }
        };
        if x > 0 {
            visit(index - 1);
        }
        if x + 1 < width {
            visit(index + 1);
        }
        if y > 0 {
            visit(index - width);
        }
        if y + 1 < height {
            visit(index + width);
        }
    }
    Ok(region)
}

/// Complements the region over the whole in-bounds frame.
fn invert_region<E>(
    region: &mut BitRegion,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), PaintBucketControlledError<E>> {
    for (word_index, word) in region.words.iter_mut().enumerate() {
        if word_index % 1024 == 0 {
            checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
        }
        *word = !*word;
    }
    let tail = region.len % 64;
    if tail != 0 {
        let last = region.words.len() - 1;
        region.words[last] &= (1_u64 << tail) - 1;
    }
    Ok(())
}

/// Separable square dilation, erosion and inward stroke with zero padding.
fn morphology<E>(
    region: &BitRegion,
    width: usize,
    height: usize,
    reach: usize,
    stroke: u8,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<f32>, PaintBucketControlledError<E>> {
    let total = width * height;
    // A full window is 2*reach+1 samples. Outside-frame samples are zeros, so
    // a window is fully inside the region only when its clipped count equals
    // this full-window count.
    // Horizontal and vertical populations never exceed 81, including
    // the incoming tap, since the outgoing tap is subtracted first.
    let minimum = if stroke == 3 {
        1
    } else {
        (2 * reach + 1) as u8
    };
    let mut horizontal = vec![0_u8; total];
    for y in 0..height {
        checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
        let row = y * width;
        let mut count = 0_u8;
        let initial_end = reach.min(width - 1);
        for column in 0..=initial_end {
            if region.get(row + column) {
                count += 1;
            }
        }
        for x in 0..width {
            horizontal[row + x] = u8::from(count >= minimum);
            if x >= reach && region.get(row + x - reach) {
                count -= 1;
            }
            let added = x + reach + 1;
            if added < width && region.get(row + added) {
                count += 1;
            }
        }
    }
    let mut mask = vec![0.0_f32; total];
    let mut counts = vec![0_u8; width];
    let initial_end = reach.min(height - 1);
    for y in 0..=initial_end {
        let row = y * width;
        for (x, count) in counts.iter_mut().enumerate() {
            *count += horizontal[row + x];
        }
    }
    for y in 0..height {
        checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
        let row = y * width;
        for (x, count) in counts.iter().enumerate() {
            let covered = *count >= minimum;
            mask[row + x] = f32::from(if stroke == 5 {
                !covered && region.get(row + x)
            } else {
                covered
            });
        }
        if y >= reach {
            let removed_row = y - reach;
            for (x, count) in counts.iter_mut().enumerate() {
                *count -= horizontal[removed_row * width + x];
            }
        }
        let added_row = y + reach + 1;
        if added_row < height {
            for (x, count) in counts.iter_mut().enumerate() {
                *count += horizontal[added_row * width + x];
            }
        }
    }
    Ok(mask)
}

/// Keep exact scalar summation order on both backends. The validated radius
/// caps the axis at 81 taps, independent of frame size.
fn gaussian_weights(context: f32) -> [f32; 2 * PAINT_BUCKET_MAX_CONTEXT as usize + 1] {
    let reach = context.ceil() as usize;
    let sigma = context * 0.5;
    let mut weights = [0.; 2 * PAINT_BUCKET_MAX_CONTEXT as usize + 1];
    let axis = &mut weights[..2 * reach + 1];
    for (i, w) in axis.iter_mut().enumerate() {
        let d = i.abs_diff(reach) as f32;
        *w = if i == reach {
            1.
        } else {
            (-(d * d) / (2. * sigma * sigma)).exp()
        };
    }
    let total = axis.iter().sum::<f32>();
    for w in axis {
        *w /= total;
    }
    weights
}

/// Applies the selected stroke shaping to the binary region.
fn build_mask<E>(
    region: &BitRegion,
    width: usize,
    height: usize,
    stroke: u8,
    context: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<f32>, PaintBucketControlledError<E>> {
    let total = width * height;
    match stroke {
        1 => {
            // 3x3 binomial coverage: centre 4, edges 2, corners 1, /16.
            let mut mask = vec![0.0_f32; total];
            for y in 0..height {
                checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
                let row = y * width;
                for x in 0..width {
                    let mut sum = 0.0_f32;
                    for dy in -1_i32..=1 {
                        let ny = y as i32 + dy;
                        if ny < 0 || ny >= height as i32 {
                            continue;
                        }
                        let nrow = ny as usize * width;
                        for dx in -1_i32..=1 {
                            let nx = x as i32 + dx;
                            if nx < 0 || nx >= width as i32 {
                                continue;
                            }
                            let weight = match dx.abs() + dy.abs() {
                                0 => 4.0_f32,
                                1 => 2.0_f32,
                                _ => 1.0_f32,
                            };
                            if region.get(nrow + nx as usize) {
                                sum += weight;
                            }
                        }
                    }
                    mask[row + x] = sum / 16.0;
                }
            }
            Ok(mask)
        }
        2 => {
            // Separable normalized Gaussian with sigma = r/2 and taps
            // -ceil(r)..=ceil(r). r == 0 is the identity region.
            if context == 0.0 {
                let mut mask = vec![0.; total];
                for (i, chunk) in mask.chunks_mut(CHECKPOINT_STRIDE).enumerate() {
                    checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
                    for (j, value) in chunk.iter_mut().enumerate() {
                        *value = f32::from(region.get(i * CHECKPOINT_STRIDE + j));
                    }
                }
                return Ok(mask);
            }
            let taps = context.ceil() as i32;
            let normalized = gaussian_weights(context);
            let mut horizontal = vec![0.0_f32; total];
            for y in 0..height {
                checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
                let row = y * width;
                for x in 0..width {
                    let mut sum = 0.0_f32;
                    for (tap_index, offset) in (-taps..=taps).enumerate() {
                        let nx = x as isize + isize::from(offset as i16);
                        if nx < 0 || nx >= width as isize {
                            continue;
                        }
                        if region.get(row + nx as usize) {
                            sum += normalized[tap_index];
                        }
                    }
                    horizontal[row + x] = sum;
                }
            }
            let mut mask = vec![0.0_f32; total];
            for y in 0..height {
                checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
                let row = y * width;
                for (tap_index, offset) in (-taps..=taps).enumerate() {
                    let ny = y as isize + isize::from(offset as i16);
                    if ny < 0 || ny >= height as isize {
                        continue;
                    }
                    let source_row = ny as usize * width;
                    let weight = normalized[tap_index];
                    for x in 0..width {
                        mask[row + x] += weight * horizontal[source_row + x];
                    }
                }
            }
            for value in &mut mask {
                *value = value.clamp(0.0, 1.0);
            }
            Ok(mask)
        }
        _ => morphology(
            region,
            width,
            height,
            context.floor() as usize,
            stroke,
            checkpoint,
        ),
    }
}

/// Linear interpolation with exact endpoints and ordinary f32 arithmetic inside.
#[inline]
fn lerp(from: f32, to: f32, amount: f32) -> f32 {
    if amount <= 0.0 {
        from
    } else if amount >= 1.0 {
        to
    } else {
        from + (to - from) * amount
    }
}

/// Mirrors the deterministic seeded blend hash used by the existing blend helpers.
#[inline]
fn dissolve_hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// The deterministic Dissolve gate for one linear pixel index.
#[inline]
fn dissolve_gate(index: u32) -> f32 {
    dissolve_hash(index) as f32 / u32::MAX as f32
}

/// Composes one input pixel with its post-stroke mask coverage (no preview).
fn compose_pixel(pixel: [f32; 4], coverage: f32, normalized: &Normalized, index: u32) -> [f32; 4] {
    let fill = normalized.color;
    let mode = normalized.blend_mode;
    if mode == 1 {
        // Fill Only: the only mode that discards the source outside the fill.
        if coverage <= 0.0 {
            return [0.0, 0.0, 0.0, 0.0];
        }
        return [
            fill[0],
            fill[1],
            fill[2],
            fill[3] * coverage * normalized.opacity,
        ];
    }

    let strength = (coverage * normalized.opacity).clamp(0.0, 1.0);
    if strength <= 0.0 {
        return pixel;
    }
    let coverage = if mode == 3 {
        if dissolve_gate(index) > strength {
            return pixel;
        }
        1.0
    } else {
        strength
    };

    let blended = paint_bucket_blend_rgb(
        mode,
        [pixel[0], pixel[1], pixel[2]],
        [fill[0], fill[1], fill[2]],
    );
    // The selector table assigns RGBA output to Color & Alpha, Transparency,
    // Opacity and Alpha Channel; Straight Color and Luminance are RGB-only.
    let alpha_writing = matches!(normalized.fill_selector, 1 | 3 | 4 | 5);
    if alpha_writing {
        [
            lerp(pixel[0], blended[0], coverage),
            lerp(pixel[1], blended[1], coverage),
            lerp(pixel[2], blended[2], coverage),
            lerp(pixel[3], fill[3], coverage),
        ]
    } else {
        // Straight Color and Luminance write RGB only and preserve source alpha.
        [
            lerp(pixel[0], blended[0], coverage),
            lerp(pixel[1], blended[1], coverage),
            lerp(pixel[2], blended[2], coverage),
            pixel[3],
        ]
    }
}

/// Whether two RGBA samples differ in any f32 bit.
#[inline]
fn pixels_differ(left: [f32; 4], right: [f32; 4]) -> bool {
    (0..4).any(|channel| left[channel].to_bits() != right[channel].to_bits())
}

/// Applies the full Paint Bucket pass with cancellation checkpoints.
///
/// The complete raster must be supplied: connectivity is global, so a tile
/// cannot be evaluated on its own. On success the returned flag is true when
/// at least one output bit differs from the input. A checkpoint error may occur
/// during composition after some pixels were written; callers must not publish
/// a partially composed frame.
pub(crate) fn apply_paint_bucket_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PaintBucketGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, PaintBucketControlledError<E>> {
    let total = width.checked_mul(height).ok_or(PaintBucketError::ExtentOverflow)?;
    if total != pixels.len() {
        return Err(PaintBucketError::InvalidPixelBuffer.into());
    }
    if total as u64 > MAX_LINEAR_PIXELS {
        return Err(PaintBucketError::ExtentOverflow.into());
    }
    checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
    if total == 0 {
        return Ok(false);
    }

    let normalized = Normalized::from_grade(grade);
    let Some(seed) = seed_index(width, height, normalized.fill_point) else {
        // Out-of-bounds seed: normal output is untouched; the view diagnostic
        // is a black frame faded in by the preview strength.
        let view = normalized.view_threshold;
        if view <= 0.0 {
            return Ok(false);
        }
        let mut changed = false;
        for (chunk_index, chunk) in pixels.chunks_mut(CHECKPOINT_STRIDE).enumerate() {
            if chunk_index > 0 {
                checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
            }
            for pixel in chunk {
                let before = *pixel;
                let output = [
                    lerp(before[0], 0.0, view),
                    lerp(before[1], 0.0, view),
                    lerp(before[2], 0.0, view),
                    lerp(before[3], 1.0, view),
                ];
                if pixels_differ(before, output) {
                    changed = true;
                }
                *pixel = output;
            }
        }
        return Ok(changed);
    };

    let mut region = build_region(pixels, width, height, &normalized, seed, checkpoint)?;
    if normalized.invert {
        invert_region(&mut region, checkpoint)?;
    }
    let mask = build_mask(
        &region,
        width,
        height,
        normalized.stroke,
        normalized.context,
        checkpoint,
    )?;

    let view = normalized.view_threshold;
    let mut changed = false;
    for y in 0..height {
        checkpoint().map_err(PaintBucketControlledError::Checkpoint)?;
        let row = y * width;
        for x in 0..width {
            let index = row + x;
            let before = pixels[index];
            let coverage = mask[index];
            let normal = compose_pixel(before, coverage, &normalized, index as u32);
            let output = if view <= 0.0 {
                normal
            } else {
                [
                    lerp(normal[0], coverage, view),
                    lerp(normal[1], coverage, view),
                    lerp(normal[2], coverage, view),
                    lerp(normal[3], 1.0, view),
                ]
            };
            if pixels_differ(before, output) {
                changed = true;
            }
            pixels[index] = output;
        }
    }
    Ok(changed)
}

/// Applies Paint Bucket to a complete straight-alpha f32 frame.
///
/// Returns whether at least one output bit changed. The frame must be
/// `width * height` RGBA samples; zero-width/zero-height empty frames are a
/// no-op, and mismatched or overflowing extents are rejected before mutation.
///
/// # Errors
///
/// Returns [`PaintBucketError::InvalidPixelBuffer`] when the buffer length
/// disagrees with the extent, or [`PaintBucketError::ExtentOverflow`] when the
/// extent's checked pixel count cannot be addressed.
pub fn paint_bucket_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &PaintBucketGrade,
) -> Result<bool, PaintBucketError> {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    match apply_paint_bucket_f32_controlled(pixels, width, height, grade, &mut checkpoint) {
        Ok(changed) => Ok(changed),
        Err(PaintBucketControlledError::PaintBucket(error)) => Err(error),
        Err(PaintBucketControlledError::Checkpoint(never)) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};

    const POINT: [f32; 2] = [0.0, 0.0];
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    /// A seed colour distinct from the black background under RGB comparison.
    const MARKER: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    #[allow(clippy::too_many_arguments)]
    fn raw(
        fill_point: [f32; 2],
        fill_selector: u8,
        tolerance: f32,
        view_threshold: f32,
        stroke: u8,
        context: f32,
        invert_fill: f32,
        color: [f32; 4],
        opacity: f32,
        blend_mode: u8,
    ) -> Result<PaintBucketGrade, PaintBucketError> {
        PaintBucketGrade::new(
            fill_point,
            fill_selector,
            tolerance,
            view_threshold,
            stroke,
            context,
            invert_fill,
            color,
            opacity,
            blend_mode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn make(
        fill_point: [f32; 2],
        fill_selector: u8,
        tolerance: f32,
        view_threshold: f32,
        stroke: u8,
        context: f32,
        invert_fill: f32,
        color: [f32; 4],
        opacity: f32,
        blend_mode: u8,
    ) -> PaintBucketGrade {
        raw(
            fill_point,
            fill_selector,
            tolerance,
            view_threshold,
            stroke,
            context,
            invert_fill,
            color,
            opacity,
            blend_mode,
        )
        .expect("valid Paint Bucket grade")
    }

    /// Hard-edged region membership probe for tolerance-zero RGB equality.
    fn hard(point: [f32; 2], selector: u8, tolerance: f32) -> PaintBucketGrade {
        make(point, selector, tolerance, 0.0, 2, 0.0, 0.0, RED, 100.0, 2)
    }

    fn paint(
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        grade: &PaintBucketGrade,
    ) -> bool {
        paint_bucket_frame_f32(pixels, width, height, grade).expect("valid frame and grade")
    }

    fn changed<const N: usize>(
        pixels: &mut [[f32; 4]; N],
        width: usize,
        height: usize,
        grade: &PaintBucketGrade,
    ) -> bool {
        paint(pixels, width, height, grade)
    }

    /// Renders a frame with a fully opaque, Fill Only fill and returns the
    /// output alpha. Fill Only writes `fill.a * coverage * opacity` for any
    /// positive coverage (and zero for empty coverage), so alpha is exactly the
    /// post-shaping coverage `m` for every stroke.
    fn mask_probe(
        width: usize,
        height: usize,
        region_positions: &[(usize, usize)],
        stroke: u8,
        context: f32,
        invert: bool,
    ) -> Vec<f32> {
        assert!(!region_positions.is_empty());
        let mut pixels = vec![BLACK; width * height];
        for &(x, y) in region_positions {
            pixels[y * width + x] = MARKER;
        }
        let seed = region_positions[0];
        let grade = make(
            [seed.0 as f32, seed.1 as f32],
            2,
            0.0,
            0.0,
            stroke,
            context,
            f32::from(u8::from(invert)),
            RED,
            100.0,
            1,
        );
        let _changed = paint(&mut pixels, width, height, &grade);
        pixels.iter().map(|pixel| pixel[3]).collect()
    }

    fn bits_of_slice(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
        pixels
            .iter()
            .map(|pixel| {
                [
                    pixel[0].to_bits(),
                    pixel[1].to_bits(),
                    pixel[2].to_bits(),
                    pixel[3].to_bits(),
                ]
            })
            .collect()
    }

    fn all_positions(width: usize, height: usize) -> Vec<(usize, usize)> {
        (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).collect()
    }

    fn rgba_bytes(r: u8, g: u8, b: u8, a: u8) -> [f32; 4] {
        [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(a) / 255.0,
        ]
    }

    /// One matching seed plus one candidate, with Fill Only so a fully covered
    /// candidate becomes the exact RGBA fill colour.
    fn linked(seed: [f32; 4], candidate: [f32; 4], selector: u8, tolerance: f32) -> bool {
        let grade = make(
            [0.0, 0.0],
            selector,
            tolerance,
            0.0,
            2,
            0.0,
            0.0,
            RED,
            100.0,
            1,
        );
        let mut pixels = [seed, candidate];
        let _changed = paint(&mut pixels, 2, 1, &grade);
        assert_eq!(pixels[0], RED, "the seed is always reflexively selected");
        pixels[1] == RED
    }

    /// Applies a hard Fill Only mask probe with an explicit seed position and
    /// returns which output pixels were filled.
    fn fill_flags(
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        seed: [f32; 2],
        selector: u8,
        tolerance: f32,
    ) -> Vec<bool> {
        let grade = make(seed, selector, tolerance, 0.0, 2, 0.0, 0.0, RED, 100.0, 1);
        let _changed = paint(pixels, width, height, &grade);
        pixels.iter().map(|pixel| *pixel == RED).collect()
    }

    #[test]
    fn l05_selector_membership_tolerance_boundaries_and_quantization() {
        let b = |value: u8| f32::from(value) / 255.0;

        // 1 — Color & Alpha: every straight RGBA component participates.
        let s = rgba_bytes(100, 110, 120, 130);
        assert!(linked(s, s, 1, 0.0));
        assert!(linked(s, rgba_bytes(110, 100, 120, 140), 1, 10.0));
        assert!(!linked(s, rgba_bytes(111, 110, 120, 130), 1, 10.0));
        assert!(!linked(s, rgba_bytes(100, 110, 120, 141), 1, 10.0));
        assert!(!linked(s, rgba_bytes(89, 110, 120, 130), 1, 10.0));
        assert!(!linked(s, rgba_bytes(110, 100, 120, 140), 1, 0.0));
        assert!(linked(s, rgba_bytes(100, 111, 119, 129), 1, 1.0));
        assert!(!linked(s, rgba_bytes(100, 112, 120, 130), 1, 1.0));
        // Quantized buckets, not raw float equality, own the tolerance zero test.
        assert!(linked(
            [0.001, 0.001, 0.001, 1.0],
            [0.001_9, 0.001, 0.001, 1.0],
            1,
            0.0
        ));
        assert!(!linked(
            [0.001, 0.001, 0.001, 1.0],
            [0.003, 0.001, 0.001, 1.0],
            1,
            0.0
        ));
        // Differences are quantized before comparison: 10.4 rounds to ten codes
        // away, 10.6 rounds to eleven.
        assert!(linked(
            s,
            [b(110) + 0.4 / 255.0, b(110), b(120), b(130)],
            1,
            10.0
        ));
        assert!(!linked(
            s,
            [b(110) + 0.6 / 255.0, b(110), b(120), b(130)],
            1,
            10.0
        ));
        let zero = rgba_bytes(0, 0, 0, 0);
        let white = rgba_bytes(255, 255, 255, 255);
        assert!(!linked(zero, white, 1, 254.0));
        assert!(linked(zero, white, 1, 255.0));
        assert!(linked(s, white, 1, 255.0));

        // 2 — Straight Color: RGB participates and straight alpha never does.
        let s = rgba_bytes(100, 100, 100, 128);
        assert!(linked(s, rgba_bytes(125, 75, 100, 0), 2, 25.0));
        assert!(!linked(s, rgba_bytes(126, 100, 100, 128), 2, 25.0));
        assert!(!linked(s, rgba_bytes(74, 100, 100, 128), 2, 25.0));
        assert!(linked(s, rgba_bytes(100, 100, 100, 0), 2, 0.0));
        assert!(linked(s, rgba_bytes(100, 100, 100, 255), 2, 0.0));
        let s = rgba_bytes(0, 0, 0, 128);
        assert!(!linked(s, rgba_bytes(255, 255, 255, 0), 2, 254.0));
        assert!(linked(s, rgba_bytes(255, 255, 255, 0), 2, 255.0));
        // Alpha is ignored, so a same-RGB opaque candidate matches a transparent seed.
        assert!(linked(
            rgba_bytes(20, 40, 60, 0),
            rgba_bytes(20, 40, 60, 255),
            2,
            0.0
        ));

        // 3 — Transparency: an absolute low-alpha class, not seed-relative alpha.
        assert!(linked(
            rgba_bytes(10, 200, 30, 5),
            rgba_bytes(200, 10, 30, 9),
            3,
            10.0
        ));
        assert!(linked(
            rgba_bytes(10, 200, 30, 5),
            rgba_bytes(200, 10, 30, 10),
            3,
            10.0
        ));
        assert!(!linked(
            rgba_bytes(10, 200, 30, 5),
            rgba_bytes(200, 10, 30, 15),
            3,
            10.0
        ));
        assert!(linked(
            rgba_bytes(10, 200, 30, 0),
            rgba_bytes(200, 10, 30, 0),
            3,
            0.0
        ));
        assert!(!linked(
            rgba_bytes(10, 200, 30, 0),
            rgba_bytes(200, 10, 30, 1),
            3,
            0.0
        ));
        assert!(linked(
            rgba_bytes(10, 200, 30, 100),
            rgba_bytes(1, 2, 3, 255),
            3,
            255.0
        ));
        assert!(linked(
            rgba_bytes(10, 200, 30, 255),
            rgba_bytes(1, 2, 3, 255),
            3,
            255.0
        ));

        // 4 — Opacity: an absolute high-alpha class.
        assert!(linked(
            rgba_bytes(7, 8, 9, 250),
            rgba_bytes(90, 91, 92, 245),
            4,
            10.0
        ));
        assert!(!linked(
            rgba_bytes(7, 8, 9, 250),
            rgba_bytes(90, 91, 92, 244),
            4,
            10.0
        ));
        assert!(linked(
            rgba_bytes(7, 8, 9, 250),
            rgba_bytes(90, 91, 92, 255),
            4,
            10.0
        ));
        assert!(linked(
            rgba_bytes(7, 8, 9, 255),
            rgba_bytes(90, 91, 92, 255),
            4,
            0.0
        ));
        assert!(!linked(
            rgba_bytes(7, 8, 9, 255),
            rgba_bytes(90, 91, 92, 254),
            4,
            0.0
        ));
        assert!(linked(
            rgba_bytes(7, 8, 9, 100),
            rgba_bytes(1, 2, 3, 0),
            4,
            255.0
        ));
        let mut too_transparent = [rgba_bytes(1, 2, 3, 200), rgba_bytes(4, 5, 6, 255)];
        let grade = make([0.0, 0.0], 4, 10.0, 0.0, 2, 0.0, 0.0, RED, 100.0, 1);
        assert!(paint(&mut too_transparent, 2, 1, &grade));
        assert_eq!(
            bits_of_slice(&too_transparent),
            bits_of_slice(&[[0.0_f32; 4]; 2])
        );

        // 5 — Alpha Channel: transparent and opaque absolute classes are global.
        assert!(linked(
            rgba_bytes(9, 9, 9, 30),
            rgba_bytes(200, 1, 2, 0),
            5,
            50.0
        ));
        assert!(linked(
            rgba_bytes(9, 9, 9, 30),
            rgba_bytes(200, 1, 2, 50),
            5,
            50.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 30),
            rgba_bytes(200, 1, 2, 51),
            5,
            50.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 30),
            rgba_bytes(200, 1, 2, 255),
            5,
            50.0
        ));
        assert!(linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(200, 1, 2, 205),
            5,
            50.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(200, 1, 2, 204),
            5,
            50.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(200, 1, 2, 0),
            5,
            50.0
        ));
        assert!(linked(
            rgba_bytes(5, 5, 5, 0),
            rgba_bytes(1, 2, 3, 0),
            5,
            0.0
        ));
        assert!(!linked(
            rgba_bytes(5, 5, 5, 0),
            rgba_bytes(1, 2, 3, 1),
            5,
            0.0
        ));
        assert!(linked(
            rgba_bytes(5, 5, 5, 255),
            rgba_bytes(1, 2, 3, 255),
            5,
            0.0
        ));
        assert!(!linked(
            rgba_bytes(5, 5, 5, 255),
            rgba_bytes(1, 2, 3, 254),
            5,
            0.0
        ));
        assert!(linked(
            rgba_bytes(5, 5, 5, 100),
            rgba_bytes(1, 2, 3, 255),
            5,
            255.0
        ));
        // At tolerance 128 the seed chooses one class; the opaque class is
        // alpha >= 127, so its overlap with the transparent class still fills.
        assert!(linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(1, 2, 3, 127),
            5,
            128.0
        ));
        assert!(linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(1, 2, 3, 128),
            5,
            128.0
        ));
        assert!(linked(
            rgba_bytes(9, 9, 9, 230),
            rgba_bytes(1, 2, 3, 129),
            5,
            128.0
        ));
        assert!(linked(
            rgba_bytes(9, 9, 9, 10),
            rgba_bytes(1, 2, 3, 128),
            5,
            128.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 10),
            rgba_bytes(1, 2, 3, 129),
            5,
            128.0
        ));
        assert!(!linked(
            rgba_bytes(9, 9, 9, 10),
            rgba_bytes(1, 2, 3, 255),
            5,
            128.0
        ));
        let mut middle = [
            rgba_bytes(5, 5, 5, 100),
            rgba_bytes(1, 2, 3, 0),
            rgba_bytes(1, 2, 3, 50),
            rgba_bytes(1, 2, 3, 205),
            rgba_bytes(1, 2, 3, 255),
        ];
        let grade = make([0.0, 0.0], 5, 50.0, 0.0, 2, 0.0, 0.0, RED, 100.0, 1);
        assert!(paint(&mut middle, 5, 1, &grade));
        assert_eq!(bits_of_slice(&middle), bits_of_slice(&[[0.0_f32; 4]; 5]));

        // 6 — Luminance: quantized display luma, alpha ignored.
        let gray = |value: f32| [value / 255.0, value / 255.0, value / 255.0, 0.2];
        assert!(linked([1.0, 0.0, 0.0, 0.5], gray(54.0), 6, 0.0));
        assert!(!linked([1.0, 0.0, 0.0, 0.5], gray(55.0), 6, 0.0));
        assert!(linked([0.0, 1.0, 0.0, 0.5], gray(182.0), 6, 0.0));
        assert!(!linked([0.0, 1.0, 0.0, 0.5], gray(183.0), 6, 0.0));
        assert!(linked([0.0, 0.0, 1.0, 0.5], gray(18.0), 6, 0.0));
        assert!(!linked([0.0, 0.0, 1.0, 0.5], gray(19.0), 6, 0.0));
        let seed = [77.0 / 255.0, 77.0 / 255.0, 77.0 / 255.0, 0.2];
        assert!(linked(seed, gray(77.0), 6, 0.0));
        assert!(linked(seed, gray(78.0), 6, 1.0));
        assert!(linked(seed, gray(76.0), 6, 1.0));
        assert!(!linked(seed, gray(79.0), 6, 1.0));
        assert!(!linked(seed, gray(75.0), 6, 1.0));
        assert!(linked([0.3, 0.3, 0.3, 0.2], [0.3, 0.3, 0.3, 0.9], 6, 0.0));
        assert!(!linked(
            [0.3, 0.3, 0.3, 0.2],
            [0.3, 0.3 + 2.0 / 255.0, 0.3, 0.2],
            6,
            0.0
        ));
        assert!(linked(
            [0.3, 0.3, 0.3, 0.2],
            [0.3, 0.3 + 2.0 / 255.0, 0.3, 0.2],
            6,
            1.0
        ));
    }

    #[test]
    fn l01_grade_defaults_ranges_validation_and_finite_unrestricted_fields() {
        let default = PaintBucketGrade::default();
        assert_eq!(default.fill_point(), [128.0, 128.0]);
        assert_eq!(default.fill_selector(), 1);
        assert_eq!(default.tolerance(), 50.0);
        assert_eq!(default.view_threshold(), 0.0);
        assert_eq!(default.stroke(), 1);
        assert_eq!(default.context(), 3.0);
        assert_eq!(default.invert_fill(), 0.0);
        assert_eq!(default.color(), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(default.opacity(), 100.0);
        assert_eq!(default.blend_mode(), 2);

        let extreme = make(
            [-1_000_000.5, 9_000_000.25],
            6,
            255.0,
            1.0,
            5,
            40.0,
            1.0,
            [-2.0, 0.5, 4.0, -1.0],
            100.0,
            23,
        );
        assert_eq!(extreme.fill_point(), [-1_000_000.5, 9_000_000.25]);
        assert_eq!(extreme.color(), [-2.0, 0.5, 4.0, -1.0]);
        assert_eq!(extreme.opacity(), 100.0);
        let negative_zero = make(
            [-0.0, -0.0],
            1,
            -0.0,
            -0.0,
            1,
            -0.0,
            -0.0,
            [-0.0, -0.0, -0.0, -0.0],
            -0.0,
            2,
        );
        assert_eq!(negative_zero.fill_point().map(f32::to_bits), [0, 0]);
        assert_eq!(negative_zero.tolerance().to_bits(), 0);
        assert_eq!(negative_zero.view_threshold().to_bits(), 0);
        assert_eq!(negative_zero.context().to_bits(), 0);
        assert_eq!(negative_zero.invert_fill().to_bits(), 0);
        assert_eq!(negative_zero.opacity().to_bits(), 0);
        assert_eq!(negative_zero.color().map(f32::to_bits), [0, 0, 0, 0]);
        assert!(raw([0.0, 0.0], 1, 0.0, 0.0, 1, 0.0, 0.0, RED, 0.0, 2).is_ok());
        assert!(raw([0.0, 0.0], 1, 0.0, 0.0, 1, 0.0, 0.0, RED, 100.0, 1).is_ok());

        for (field, code) in [
            ("fill_selector", 0),
            ("fill_selector", 7),
            ("stroke", 0),
            ("stroke", 6),
            ("blend_mode", 0),
            ("blend_mode", 24),
        ] {
            let result = match field {
                "fill_selector" => raw(POINT, code, 50.0, 0.0, 1, 3.0, 0.0, RED, 100.0, 2),
                "stroke" => raw(POINT, 1, 50.0, 0.0, code, 3.0, 0.0, RED, 100.0, 2),
                _ => raw(POINT, 1, 50.0, 0.0, 1, 3.0, 0.0, RED, 100.0, code),
            };
            assert!(
                matches!(result, Err(PaintBucketError::InvalidOption { field: rejected, code: got }) if rejected == field && got == code),
                "{field}={code} must be an invalid option"
            );
        }

        for &(field, minimum, maximum, below, above) in &[
            ("tolerance", 0.0_f32, 255.0_f32, -0.01_f32, 255.01_f32),
            ("view_threshold", 0.0, 1.0, -0.0001, 1.0001),
            ("context", 0.0, 40.0, -0.01, 40.01),
            ("invert_fill", 0.0, 1.0, -0.001, 1.001),
            ("opacity", 0.0, 100.0, -0.01, 100.01),
        ] {
            let set = |values: [f32; 5]| -> Result<PaintBucketGrade, PaintBucketError> {
                raw(
                    POINT, 1, values[0], values[1], 1, values[2], values[3], RED, values[4], 2,
                )
            };
            let base = [50.0_f32, 0.0, 3.0, 0.0, 100.0];
            let index = match field {
                "tolerance" => 0,
                "view_threshold" => 1,
                "context" => 2,
                "invert_fill" => 3,
                _ => 4,
            };
            let mut min_value = base;
            min_value[index] = minimum;
            assert!(set(min_value).is_ok(), "{field} minimum is inclusive");
            let mut max_value = base;
            max_value[index] = maximum;
            assert!(set(max_value).is_ok(), "{field} maximum is inclusive");
            let mut too_low = base;
            too_low[index] = below;
            assert!(
                matches!(set(too_low), Err(PaintBucketError::OutOfRange(name)) if name == field),
                "{field}={below} must be rejected as out of range"
            );
            let mut too_high = base;
            too_high[index] = above;
            assert!(
                matches!(set(too_high), Err(PaintBucketError::OutOfRange(name)) if name == field),
                "{field}={above} must be rejected as out of range"
            );
        }

        assert!(matches!(
            raw([f32::NAN, 0.0], 1, 50.0, 0.0, 1, 3.0, 0.0, RED, 100.0, 2),
            Err(PaintBucketError::NonFinite("fill_point"))
        ));
        assert!(matches!(
            raw(
                [0.0, f32::INFINITY],
                1,
                50.0,
                0.0,
                1,
                3.0,
                0.0,
                RED,
                100.0,
                2
            ),
            Err(PaintBucketError::NonFinite("fill_point"))
        ));
        assert!(matches!(
            raw(POINT, 1, f32::NAN, 0.0, 1, 3.0, 0.0, RED, 100.0, 2),
            Err(PaintBucketError::NonFinite("tolerance"))
        ));
        assert!(matches!(
            raw(
                POINT,
                1,
                50.0,
                f32::NEG_INFINITY,
                1,
                3.0,
                0.0,
                RED,
                100.0,
                2
            ),
            Err(PaintBucketError::NonFinite("view_threshold"))
        ));
        assert!(matches!(
            raw(POINT, 1, 50.0, 0.0, 1, f32::NAN, 0.0, RED, 100.0, 2),
            Err(PaintBucketError::NonFinite("context"))
        ));
        assert!(matches!(
            raw(POINT, 1, 50.0, 0.0, 1, 3.0, f32::INFINITY, RED, 100.0, 2),
            Err(PaintBucketError::NonFinite("invert_fill"))
        ));
        assert!(matches!(
            raw(POINT, 1, 50.0, 0.0, 1, 3.0, 0.0, RED, f32::NAN, 2),
            Err(PaintBucketError::NonFinite("opacity"))
        ));
        for index in 0..4 {
            let mut color = RED;
            color[index] = f32::INFINITY;
            assert!(
                matches!(
                    raw(POINT, 1, 50.0, 0.0, 1, 3.0, 0.0, color, 100.0, 2),
                    Err(PaintBucketError::NonFinite("color"))
                ),
                "color[{index}] must be finite"
            );
        }
        let error = raw(POINT, 1, f32::NAN, 0.0, 1, 3.0, 0.0, RED, 100.0, 2).unwrap_err();
        assert_eq!(error.to_string(), "paint bucket tolerance must be finite");
    }

    #[test]
    fn l02_option_tables_expose_exact_bilingual_34_choice_catalogue() {
        fn check(options: &[PaintBucketOption], expected: &[(u8, &str, &str)]) {
            assert_eq!(options.len(), expected.len());
            for (option, &(code, zh, en)) in options.iter().zip(expected) {
                assert_eq!(option.code, code);
                assert_eq!(option.zh, zh);
                assert_eq!(option.en, en);
                assert!(!option.zh.is_empty());
                assert!(!option.en.is_empty());
            }
        }

        check(
            &PAINT_BUCKET_FILL_SELECTOR_OPTIONS,
            &[
                (1, "颜色和 Alpha", "Color & Alpha"),
                (2, "仅 RGB", "RGB Only"),
                (3, "透明度", "Transparency"),
                (4, "不透明度", "Opacity"),
                (5, "全图 Alpha 类别", "Global Alpha Class"),
                (6, "亮度（项目扩展）", "Luminance (Project Extension)"),
            ],
        );
        check(
            &PAINT_BUCKET_STROKE_OPTIONS,
            &[
                (1, "抗锯齿", "Antialias"),
                (2, "羽化", "Feather"),
                (3, "扩展", "Spread"),
                (4, "收缩", "Choke"),
                (5, "内描边", "Inner Stroke"),
            ],
        );
        check(
            &PAINT_BUCKET_BLEND_MODE_OPTIONS,
            &[
                (1, "仅填充", "Fill Only"),
                (2, "正常", "Normal"),
                (3, "溶解", "Dissolve"),
                (4, "正片叠底", "Multiply"),
                (5, "滤色", "Screen"),
                (6, "叠加", "Overlay"),
                (7, "变暗", "Darken"),
                (8, "变亮", "Lighten"),
                (9, "颜色减淡", "Color Dodge"),
                (10, "颜色加深", "Color Burn"),
                (11, "强光", "Hard Light"),
                (12, "柔光", "Soft Light"),
                (13, "差值", "Difference"),
                (14, "排除", "Exclusion"),
                (15, "相减", "Subtract"),
                (16, "线性加深", "Linear Burn"),
                (17, "线性减淡", "Linear Dodge"),
                (18, "亮光", "Vivid Light"),
                (19, "线性光", "Linear Light"),
                (20, "点光", "Pin Light"),
                (21, "强混合", "Hard Mix"),
                (22, "色相", "Hue"),
                (23, "明度", "Luminosity"),
            ],
        );
        assert_eq!(
            PAINT_BUCKET_FILL_SELECTOR_OPTIONS.len()
                + PAINT_BUCKET_STROKE_OPTIONS.len()
                + PAINT_BUCKET_BLEND_MODE_OPTIONS.len(),
            34
        );

        let mut labels = HashMap::new();
        for option in PAINT_BUCKET_FILL_SELECTOR_OPTIONS
            .iter()
            .chain(&PAINT_BUCKET_STROKE_OPTIONS)
            .chain(&PAINT_BUCKET_BLEND_MODE_OPTIONS)
        {
            assert!(labels.insert((option.zh, option.en), option.code).is_none());
        }
        assert_eq!(labels.len(), 34);

        for code in 1..=6_u8 {
            assert_eq!(
                paint_bucket_fill_selector_from_key(&code.to_string()),
                Some(code)
            );
        }
        for code in 1..=5_u8 {
            assert_eq!(paint_bucket_stroke_from_key(&code.to_string()), Some(code));
        }
        for code in 1..=23_u8 {
            assert_eq!(
                paint_bucket_blend_mode_from_key(&code.to_string()),
                Some(code)
            );
        }
        for bad in ["", "0", "24", "01", "+1", "-1", " 1", "1 ", "1.0", "abc"] {
            assert_eq!(paint_bucket_fill_selector_from_key(bad), None, "{bad:?}");
            assert_eq!(paint_bucket_stroke_from_key(bad), None, "{bad:?}");
            assert_eq!(paint_bucket_blend_mode_from_key(bad), None, "{bad:?}");
        }
        assert_eq!(paint_bucket_fill_selector_from_key("7"), None);
        assert_eq!(paint_bucket_stroke_from_key("6"), None);
        assert_eq!(paint_bucket_stroke_from_key("7"), None);
        assert_eq!(paint_bucket_blend_mode_from_key("23"), Some(23));
        assert_eq!(paint_bucket_fill_selector_from_key("6"), Some(6));
        assert_eq!(paint_bucket_stroke_from_key("5"), Some(5));

        let mut core_names = std::collections::BTreeSet::new();
        assert_eq!(
            paint_bucket_core_blend_mode(1),
            None,
            "Fill Only has no core enum"
        );
        for code in 2..=23_u8 {
            let mode = paint_bucket_core_blend_mode(code).expect("standard blend code maps");
            assert!(
                core_names.insert(format!("{mode:?}")),
                "unique core mode {code}"
            );
        }
        assert_eq!(core_names.len(), 22);
        assert_eq!(paint_bucket_core_blend_mode(2), Some(BlendMode::Normal));
        assert_eq!(
            paint_bucket_core_blend_mode(23),
            Some(BlendMode::Luminosity)
        );
        assert_eq!(paint_bucket_core_blend_mode(0), None);
        assert_eq!(paint_bucket_core_blend_mode(24), None);
    }

    #[test]
    fn l03_grade_identity_hash_covers_every_field_and_matches_op_signature() {
        let base = make(
            [1.5, 2.5],
            2,
            11.0,
            0.2,
            3,
            4.0,
            0.4,
            [0.1, 0.2, 0.3, 0.4],
            70.0,
            5,
        );
        let variants = [
            make(
                [3.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                3,
                11.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                12.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.3,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                4,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                5.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                4.0,
                0.6,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.2, 0.2, 0.3, 0.4],
                70.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                71.0,
                5,
            ),
            make(
                [1.5, 2.5],
                2,
                11.0,
                0.2,
                3,
                4.0,
                0.4,
                [0.1, 0.2, 0.3, 0.4],
                70.0,
                6,
            ),
        ];
        let mut hashes = std::collections::HashSet::new();
        assert!(hashes.insert(hash_grade(&base)));
        for variant in &variants {
            assert_ne!(*variant, base);
            assert!(
                hashes.insert(hash_grade(variant)),
                "each field changes identity"
            );
        }
        assert_eq!(hashes.len(), 11);
        assert!(!hashes.contains(&hash_grade(&PaintBucketGrade::default())));

        let op = crate::EffectRenderOp::PaintBucket { grade: base };
        let mut expected = DefaultHasher::new();
        179_u8.hash(&mut expected);
        base.hash_signature(&mut expected);
        let mut actual = DefaultHasher::new();
        op.hash_signature(&mut actual);
        assert_eq!(actual.finish(), expected.finish());
    }

    fn hash_grade(grade: &PaintBucketGrade) -> u64 {
        let mut hasher = DefaultHasher::new();
        grade.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn l04_property_schema_pins_ten_controls_authoritative_order_units_and_enum_catalogues() {
        use crate::EffectType;
        use mondrian_core::automation::{ParameterUnit, PropertyValueType};
        use mondrian_core::Color;
        use mondrian_core::PropertyValue;

        let effect_type = EffectType::PaintBucket;
        assert_eq!(effect_type.key(), "builtin.paint_bucket");
        assert_eq!(EffectType::from_key("builtin.paint_bucket"), effect_type);
        assert_eq!(effect_type.display_name(), "油漆桶");
        assert_eq!(effect_type.category_path(), vec!["生成器"]);
        assert_eq!(effect_type.property_namespace(), "paint_bucket");
        assert_eq!(
            effect_type.property_path("fill_point"),
            "effect.paint_bucket.fill_point"
        );
        let definition = crate::effect_definition(&effect_type).expect("paint bucket definition");
        assert_eq!(definition.key(), "builtin.paint_bucket");
        assert_eq!(definition.display_name(), "油漆桶");
        assert_eq!(definition.category_path(), ["生成器"]);
        let properties = definition.default_properties();
        assert_eq!(properties.iter().count(), 10);

        let names = [
            "fill_point",
            "fill_selector",
            "tolerance",
            "view_threshold",
            "stroke",
            "context",
            "invert_fill",
            "color",
            "opacity",
            "blend_mode",
        ];
        let labels = [
            "填充点",
            "填充选择器",
            "容差",
            "蒙版预览强度",
            "描边",
            "边缘半径",
            "反转填充",
            "颜色",
            "不透明度",
            "混合模式",
        ];
        for (index, (name, label)) in names.iter().zip(labels).enumerate() {
            let path = effect_type.property_path(name);
            let property = properties
                .property(&path)
                .unwrap_or_else(|| panic!("missing Paint Bucket property {name}"));
            assert_eq!(property.descriptor.path, path);
            assert_eq!(property.descriptor.display_name, label, "{name} label");
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("油漆桶")
            );
            assert_eq!(
                property.descriptor.ui_metadata.display_order,
                Some(index as u32),
                "catalog order must match the ten-parameter order for {name}"
            );
            assert!(!property.descriptor.ui_metadata.supports_spatial);
        }
        assert!(properties.property(&effect_type.property_path("mode")).is_none());

        for (name, label, default, minimum, maximum, step, unit) in [
            (
                "tolerance",
                "容差",
                50.0_f32,
                0.0_f32,
                255.0_f32,
                1.0_f64,
                ParameterUnit::Unitless,
            ),
            (
                "view_threshold",
                "蒙版预览强度",
                0.0,
                0.0,
                1.0,
                0.01,
                ParameterUnit::Normalized,
            ),
            (
                "context",
                "边缘半径",
                3.0,
                0.0,
                40.0,
                1.0,
                ParameterUnit::Pixels,
            ),
            (
                "invert_fill",
                "反转填充",
                0.0,
                0.0,
                1.0,
                0.01,
                ParameterUnit::Normalized,
            ),
            (
                "opacity",
                "不透明度",
                100.0,
                0.0,
                100.0,
                1.0,
                ParameterUnit::Percent,
            ),
        ] {
            let property = properties
                .property(&effect_type.property_path(name))
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(property.descriptor.display_name, label);
            assert_eq!(
                property.descriptor.schema.value_type,
                PropertyValueType::Float
            );
            assert_eq!(property.descriptor.schema.unit, unit, "{name} unit");
            assert_eq!(
                property.descriptor.schema.default_value,
                PropertyValue::Float(default)
            );
            assert_eq!(
                property.evaluate(mondrian_core::TimelineTime::ZERO),
                PropertyValue::Float(default)
            );
            assert!(property.descriptor.schema.enum_options.is_empty());
            let numeric =
                property.descriptor.schema.numeric.as_ref().expect("bounded numeric property");
            assert_eq!(numeric.len(), 1, "{name} has exactly one numeric channel");
            let contract = numeric.first().expect("one numeric contract");
            assert_eq!(contract.hard_range.min, f64::from(minimum));
            assert_eq!(contract.hard_range.max, f64::from(maximum));
            assert_eq!(contract.step, Some(step));
        }

        let point = properties
            .property(&effect_type.property_path("fill_point"))
            .expect("fill_point");
        assert_eq!(point.descriptor.schema.value_type, PropertyValueType::Vec2);
        assert_eq!(point.descriptor.schema.unit, ParameterUnit::Pixels);
        assert_eq!(
            point.descriptor.schema.default_value,
            PropertyValue::Vec2(glam::Vec2::new(128.0, 128.0))
        );
        assert_eq!(
            point.evaluate(mondrian_core::TimelineTime::ZERO),
            PropertyValue::Vec2(glam::Vec2::new(128.0, 128.0))
        );
        assert!(point.descriptor.schema.numeric.is_none());
        assert!(point.descriptor.schema.enum_options.is_empty());

        let color = properties.property(&effect_type.property_path("color")).expect("color");
        assert_eq!(color.descriptor.schema.value_type, PropertyValueType::Color);
        assert_eq!(color.descriptor.schema.unit, ParameterUnit::Unitless);
        let expected_red = PropertyValue::Color(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
        assert_eq!(color.descriptor.schema.default_value, expected_red);
        assert_eq!(
            color.evaluate(mondrian_core::TimelineTime::ZERO),
            expected_red
        );
        assert!(color.descriptor.schema.numeric.is_none());
        assert!(color.descriptor.schema.enum_options.is_empty());

        for (name, label, default_code, options) in [
            (
                "fill_selector",
                "填充选择器",
                "1",
                &PAINT_BUCKET_FILL_SELECTOR_OPTIONS[..],
            ),
            ("stroke", "描边", "1", &PAINT_BUCKET_STROKE_OPTIONS[..]),
            (
                "blend_mode",
                "混合模式",
                "2",
                &PAINT_BUCKET_BLEND_MODE_OPTIONS[..],
            ),
        ] {
            let property = properties
                .property(&effect_type.property_path(name))
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(property.descriptor.display_name, label);
            assert_eq!(
                property.descriptor.schema.value_type,
                PropertyValueType::Enum
            );
            assert_eq!(property.descriptor.schema.unit, ParameterUnit::Unitless);
            assert_eq!(
                property.descriptor.schema.default_value,
                PropertyValue::Enum(default_code.to_owned())
            );
            assert_eq!(
                property.evaluate(mondrian_core::TimelineTime::ZERO),
                PropertyValue::Enum(default_code.to_owned())
            );
            assert!(
                !property.descriptor.schema.is_animatable,
                "{name} is a fixed numeric choice"
            );
            assert!(property.descriptor.schema.numeric.is_none());
            assert_eq!(property.descriptor.schema.enum_options.len(), options.len());
            for (option, expected) in property.descriptor.schema.enum_options.iter().zip(options) {
                assert_eq!(option.key, expected.code.to_string());
                assert_eq!(option.display_name, expected.zh);
                assert_eq!(
                    option.message_id,
                    format!("mondrian.effect.paint_bucket.{name}.{}", expected.code)
                );
                assert_eq!(option.display_rank, None);
            }
        }

        let catalog = crate::effect_library_types();
        assert!(catalog.contains(&effect_type));
        let tree = crate::effect_category_tree();
        let generated =
            tree.iter().find(|node| node.name == "生成器").expect("生成器 category root");
        assert!(generated.effects.contains(&effect_type));
    }

    #[test]
    fn full_tolerance_shortcut_is_applied_after_rounding_and_before_inversion() {
        let probes = [[0., 0., 0., 0.], [1., 1., 1., 1.], [0., 0., 0., 0.]];
        for selector in 1..=6 {
            for invert in [false, true] {
                let mut pixels = probes;
                let grade = make(
                    POINT,
                    selector,
                    254.5,
                    1.,
                    2,
                    0.,
                    f32::from(invert),
                    RED,
                    100.,
                    2,
                );
                assert!(grade.has_global_selection());
                paint(&mut pixels, 3, 1, &grade);
                let mask = f32::from(!invert);
                assert_eq!(pixels, [[mask, mask, mask, 1.]; 3]);
            }
        }
        let mut pixels = probes;
        let grade = make(POINT, 1, 254.5_f32.next_down(), 1., 2, 0., 0., RED, 100., 2);
        assert!(!grade.has_global_selection());
        paint(&mut pixels, 3, 1, &grade);
        assert_eq!(pixels, [[1.; 4], BLACK, BLACK]);
    }

    #[test]
    fn l06_flood_is_connected_four_neighbour_and_does_not_wrap() {
        // S=seed, M=a selector-matching value, O=non-matching.
        let rows = ["SMOM", "MOMO", "MOOM"];
        let mut flags_expected = vec![false; 12];
        for (y, row) in rows.iter().enumerate() {
            for (x, cell) in row.bytes().enumerate() {
                if cell == b'S' || cell == b'M' {
                    flags_expected[y * 4 + x] = (x == 0 && y <= 2) || (x == 1 && y == 0);
                }
            }
        }
        assert_eq!(flags_expected.iter().filter(|flag| **flag).count(), 4);

        for selector in [1u8, 2, 3, 4, 6] {
            let (seed, other) = match selector {
                1 => (rgba_bytes(50, 80, 110, 140), rgba_bytes(51, 80, 110, 140)),
                2 => (rgba_bytes(50, 80, 110, 255), rgba_bytes(51, 80, 110, 255)),
                3 => (rgba_bytes(50, 80, 110, 0), rgba_bytes(50, 80, 110, 1)),
                4 => (rgba_bytes(50, 80, 110, 255), rgba_bytes(50, 80, 110, 254)),
                _ => (rgba_bytes(77, 77, 77, 200), rgba_bytes(76, 76, 76, 200)),
            };
            let mut pixels = Vec::with_capacity(12);
            for row in rows {
                for cell in row.bytes() {
                    pixels.push(match cell {
                        b'S' | b'M' => seed,
                        _ => other,
                    });
                }
            }
            let flags = fill_flags(&mut pixels, 4, 3, [0.0, 0.0], selector, 0.0);
            assert_eq!(
                flags, flags_expected,
                "selector {selector} connectivity/no-wrap"
            );
            // The right-edge M cell (3,0) must not be reached from the left edge.
            assert!(!flags[3], "selector {selector} wrapped horizontally");
            // (2,1) is only diagonally adjacent to the seed's component.
            assert!(!flags[6], "selector {selector} used diagonal connectivity");
            // The isolated bottom-right M is not reached through other M cells.
            assert!(!flags[11]);
        }

        // Degenerate one-row and one-column frames exercise both boundary guards.
        for selector in [1u8, 2, 3, 4, 6] {
            let (seed, _other) = match selector {
                1 => (rgba_bytes(50, 80, 110, 140), rgba_bytes(51, 80, 110, 140)),
                3 => (rgba_bytes(50, 80, 110, 0), rgba_bytes(50, 80, 110, 1)),
                4 => (rgba_bytes(50, 80, 110, 255), rgba_bytes(50, 80, 110, 254)),
                6 => (rgba_bytes(77, 77, 77, 200), rgba_bytes(76, 76, 76, 200)),
                _ => (rgba_bytes(50, 80, 110, 255), rgba_bytes(51, 80, 110, 255)),
            };
            for (width, height) in [(5, 1), (1, 5)] {
                let mut pixels = vec![seed; width * height];
                let flags = fill_flags(&mut pixels, width, height, [0.0, 0.0], selector, 0.0);
                assert!(
                    flags.iter().all(|filled| *filled),
                    "selector {selector} {width}x{height}"
                );
            }
        }
    }

    fn normalized_gaussian_axis(context: f32) -> Vec<f32> {
        let taps = context.ceil() as i32;
        let sigma = context * 0.5;
        let mut weights = Vec::with_capacity((2 * taps + 1) as usize);
        for offset in -taps..=taps {
            weights.push(if offset == 0 {
                1.0_f32
            } else {
                let offset = offset as f32;
                (-(offset * offset) / (2.0 * sigma * sigma)).exp()
            });
        }
        let sum: f32 = weights.iter().sum();
        weights.iter().map(|weight| weight / sum).collect()
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 1e-5,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn l07_all_five_strokes_edges_context_floor_ceil_and_max_radius() {
        // Stroke 1: 3x3 binomial antialias, centre 4, edges 2, corners 1, /16.
        let probe = mask_probe(5, 5, &[(2, 2)], 1, 0.0, false);
        let mut expected = vec![0.0_f32; 25];
        for y in 0..5_usize {
            for x in 0..5_usize {
                let dx = (x as i32 - 2).abs();
                let dy = (y as i32 - 2).abs();
                expected[y * 5 + x] = match (dx, dy) {
                    (0, 0) => 4.0 / 16.0,
                    (1, 0) | (0, 1) => 2.0 / 16.0,
                    (1, 1) => 1.0 / 16.0,
                    _ => 0.0,
                };
            }
        }
        assert_eq!(probe, expected);
        assert_eq!(probe.iter().sum::<f32>(), 1.0);
        // Antialias ignores Context entirely, even at its maximum.
        let ignored = mask_probe(5, 5, &[(2, 2)], 1, 40.0, false);
        assert!(probe
            .iter()
            .zip(&ignored)
            .all(|(left, right)| left.to_bits() == right.to_bits()));
        // At an edge outside samples are skipped but the divisor stays 16.
        let corner = mask_probe(3, 3, &[(0, 0)], 1, 0.0, false);
        assert_eq!(
            corner,
            vec![
                4.0 / 16.0,
                2.0 / 16.0,
                0.0,
                2.0 / 16.0,
                1.0 / 16.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ]
        );
        assert_eq!(corner.iter().sum::<f32>(), 9.0 / 16.0);

        // Stroke 2 at Context zero is exactly the binary region.
        let identity = mask_probe(3, 3, &[(1, 1)], 2, 0.0, false);
        assert_eq!(identity, vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        // Context 1, sigma 0.5, taps +/-1: separable normalized Gaussian.
        let axis = normalized_gaussian_axis(1.0);
        let probe = mask_probe(9, 9, &[(4, 4)], 2, 1.0, false);
        for y in 0..9_usize {
            for x in 0..9_usize {
                let dx = x as i32 - 4;
                let dy = y as i32 - 4;
                let expected = if dx.abs() <= 1 && dy.abs() <= 1 {
                    axis[(1 + dx) as usize] * axis[(1 + dy) as usize]
                } else {
                    0.0
                };
                assert_close(probe[y * 9 + x], expected);
            }
        }
        assert!((probe.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        // Context 1.5 uses ceil(1.5)=2 taps and sigma=0.75, not a floored radius.
        let axis = normalized_gaussian_axis(1.5);
        let probe = mask_probe(9, 9, &[(4, 4)], 2, 1.5, false);
        for y in 0..9_usize {
            for x in 0..9_usize {
                let dx = x as i32 - 4;
                let dy = y as i32 - 4;
                let expected = if dx.abs() <= 2 && dy.abs() <= 2 {
                    axis[(2 + dx) as usize] * axis[(2 + dy) as usize]
                } else {
                    0.0
                };
                assert_close(probe[y * 9 + x], expected);
            }
        }
        assert!((probe.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        // Clipping a 3-tap feather at the frame edge drops outside taps.
        let clipped = mask_probe(5, 5, &[(0, 0)], 2, 1.0, false);
        let axis = normalized_gaussian_axis(1.0);
        assert_close(clipped[0], axis[1] * axis[1]);
        assert_close(clipped[1], axis[0] * axis[1]);
        assert_close(clipped[5], axis[1] * axis[0]);
        assert_close(clipped[6], axis[0] * axis[0]);
        assert_eq!(clipped[2], 0.0);
        assert!(clipped.iter().sum::<f32>() < 1.0);
        // Maximum Context 40: 81x81 support, sigma 20, normalized mass retained.
        let axis = normalized_gaussian_axis(40.0);
        let probe = mask_probe(81, 81, &[(40, 40)], 2, 40.0, false);
        for y in 0..81_usize {
            for x in 0..81_usize {
                let dx = x as i32 - 40;
                let dy = y as i32 - 40;
                assert_close(
                    probe[y * 81 + x],
                    axis[(40 + dx) as usize] * axis[(40 + dy) as usize],
                );
            }
        }
        assert!((probe.iter().sum::<f32>() - 1.0).abs() < 5e-4);
        assert!(probe[0] > 0.0);

        // Stroke 3: Spread is a binary Chebyshev dilation at floor(Context).
        let probe = mask_probe(7, 7, &[(3, 3)], 3, 2.9, false);
        for y in 0..7_usize {
            for x in 0..7_usize {
                let inside = (x as i32 - 3).abs() <= 2 && (y as i32 - 3).abs() <= 2;
                assert_eq!(probe[y * 7 + x], f32::from(u8::from(inside)));
            }
        }
        assert_eq!(probe.iter().sum::<f32>(), 25.0);
        let probe = mask_probe(7, 7, &[(3, 3)], 3, 0.9, false);
        assert_eq!(
            probe,
            (0..49).map(|index| f32::from(u8::from(index == 24))).collect::<Vec<_>>()
        );
        let probe = mask_probe(7, 7, &[(3, 3)], 3, 3.0, false);
        assert!(probe.iter().all(|mask| *mask == 1.0), "reach 3 covers 7x7");
        let probe = mask_probe(81, 81, &[(40, 40)], 3, 40.0, false);
        assert!(
            probe.iter().all(|mask| *mask == 1.0),
            "reach 40 covers 81x81"
        );

        // Stroke 4: Choke is a binary Chebyshev erosion; outside frame is zero.
        let region = all_positions(7, 7);
        let probe = mask_probe(7, 7, &region, 4, 2.5, false);
        for y in 0..7_usize {
            for x in 0..7_usize {
                let inside = (2..=4).contains(&x) && (2..=4).contains(&y);
                assert_eq!(probe[y * 7 + x], f32::from(u8::from(inside)));
            }
        }
        assert_eq!(probe.iter().sum::<f32>(), 9.0);
        let identity = mask_probe(5, 5, &all_positions(5, 5), 4, 0.0, false);
        assert!(identity.iter().all(|mask| *mask == 1.0));
        let probe = mask_probe(9, 9, &all_positions(9, 9), 4, 4.0, false);
        assert_eq!(
            probe,
            (0..81).map(|index| f32::from(u8::from(index == 40))).collect::<Vec<_>>()
        );
        let probe = mask_probe(9, 9, &all_positions(9, 9), 4, 5.0, false);
        assert!(
            probe.iter().all(|mask| *mask == 0.0),
            "window 11 exceeds 9x9"
        );
        let probe = mask_probe(81, 81, &all_positions(81, 81), 4, 40.0, false);
        assert_eq!(
            probe,
            (0..6561)
                .map(|index| f32::from(u8::from(index == 40 * 81 + 40)))
                .collect::<Vec<_>>()
        );

        // Stroke 5: inward border is R minus its full Chebyshev erosion.
        let region = all_positions(7, 7);
        let probe = mask_probe(7, 7, &region, 5, 1.0, false);
        for y in 0..7_usize {
            for x in 0..7_usize {
                let inside = x == 0 || x == 6 || y == 0 || y == 6;
                assert_eq!(probe[y * 7 + x], f32::from(u8::from(inside)));
            }
        }
        assert_eq!(probe.iter().sum::<f32>(), 24.0);
        let zero = mask_probe(7, 7, &region, 5, 0.0, false);
        assert!(
            zero.iter().all(|mask| *mask == 0.0),
            "zero-width stroke is empty"
        );
        let probe = mask_probe(7, 7, &region, 5, 1.9, false);
        for y in 0..7_usize {
            for x in 0..7_usize {
                let border = x == 0 || x == 6 || y == 0 || y == 6;
                assert_eq!(probe[y * 7 + x], f32::from(u8::from(border)));
            }
        }
        assert_eq!(probe.iter().sum::<f32>(), 24.0);
        let probe = mask_probe(7, 7, &region, 5, 3.0, false);
        assert_eq!(
            probe,
            (0..49).map(|index| f32::from(u8::from(index != 24))).collect::<Vec<_>>()
        );
        let probe = mask_probe(7, 7, &region, 5, 4.0, false);
        assert!(
            probe.iter().all(|mask| *mask == 1.0),
            "a fully eroded region is all border"
        );
        let single = mask_probe(3, 3, &[(1, 1)], 5, 1.0, false);
        assert_eq!(
            single,
            vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0],
            "stroke never grows outside R"
        );
    }

    #[test]
    fn l08_every_blend_code_maps_rgb_and_full_coverage_writes_alpha() {
        let source = [0.25_f32, 0.5, 0.8, 0.4];
        let fill = [0.7_f32, 0.2, 0.9, 0.6];
        let source_rgb = [source[0], source[1], source[2]];
        let fill_rgb = [fill[0], fill[1], fill[2]];

        // The numeric catalogue has no seventh selector and exactly 23 blend
        // codes; code 1 is Fill Only and has no core BlendMode counterpart.
        assert_eq!(paint_bucket_core_blend_mode(1), None);
        for code in 2..=23_u8 {
            assert!(
                paint_bucket_core_blend_mode(code).is_some(),
                "blend code {code}"
            );
        }
        assert_eq!(
            paint_bucket_blend_rgb(2, source_rgb, fill_rgb),
            fill_rgb,
            "Normal selects the fill colour"
        );
        assert_eq!(
            paint_bucket_blend_rgb(1, source_rgb, fill_rgb),
            fill_rgb,
            "Fill Only ignores the destination colour"
        );
        assert_eq!(
            paint_bucket_blend_rgb(3, source_rgb, fill_rgb),
            fill_rgb,
            "Dissolve selects the fill colour before its coverage gate"
        );

        for code in 1..=23_u8 {
            let grade = make([0.0, 0.0], 1, 0.0, 0.0, 2, 0.0, 0.0, fill, 100.0, code);
            let mut pixels = [source; 4];
            assert!(
                changed(&mut pixels, 4, 1, &grade),
                "blend code {code} must change a fully covered frame"
            );
            let expected_rgb = match code {
                1..=3 => fill_rgb,
                _ => paint_bucket_blend_rgb(code, source_rgb, fill_rgb),
            };
            assert_eq!(
                paint_bucket_blend_rgb(code, source_rgb, fill_rgb),
                expected_rgb,
                "RGB mapping for blend code {code}"
            );
            for pixel in pixels {
                assert_eq!(
                    pixel,
                    [expected_rgb[0], expected_rgb[1], expected_rgb[2], fill[3]],
                    "full-coverage RGBA for blend code {code}"
                );
            }
        }
    }

    #[test]
    fn l09_opacity_and_straight_alpha_write_classes() {
        let fill = [0.8_f32, 0.1, 0.3, 0.7];
        let fill_rgb = [fill[0], fill[1], fill[2]];

        // Color & Alpha, Transparency, Opacity and Alpha Channel write all four
        // straight-alpha channels. Each case picks a seed class the selector
        // admits; tolerance 100 admits an alpha near 77/255.
        for (selector, source_alpha, tolerance) in [
            (1_u8, 0.3_f32, 0.0_f32),
            (3, 0.3, 100.0),
            (4, 1.0, 0.0),
            (5, 0.3, 100.0),
        ] {
            let source = [0.2_f32, 0.4, 0.6, source_alpha];
            let mut pixels = [source; 2];
            let grade = make(
                [0.0, 0.0],
                selector,
                tolerance,
                0.0,
                2,
                0.0,
                0.0,
                fill,
                50.0,
                2,
            );
            assert!(
                changed(&mut pixels, 2, 1, &grade),
                "selector {selector} must write the half-opacity fill"
            );
            for pixel in pixels {
                for (channel, &source_channel) in source[..3].iter().enumerate() {
                    assert_eq!(
                        pixel[channel],
                        lerp(source_channel, fill_rgb[channel], 0.5),
                        "selector {selector} RGB channel {channel}"
                    );
                }
                assert_eq!(
                    pixel[3],
                    lerp(source_alpha, fill[3], 0.5),
                    "selector {selector} writes straight alpha"
                );
            }
        }

        // Straight Color and Luminance are RGB-only: they must never rewrite
        // the source alpha, even at a partial opacity and a different fill alpha.
        for selector in [2_u8, 6_u8] {
            let source = [0.2_f32, 0.4, 0.6, 0.3];
            let mut pixels = [source; 2];
            let grade = make([0.0, 0.0], selector, 0.0, 0.0, 2, 0.0, 0.0, fill, 50.0, 2);
            assert!(changed(&mut pixels, 2, 1, &grade), "selector {selector}");
            for pixel in pixels {
                for (channel, &source_channel) in source[..3].iter().enumerate() {
                    assert_eq!(
                        pixel[channel],
                        lerp(source_channel, fill_rgb[channel], 0.5),
                        "selector {selector} RGB channel {channel}"
                    );
                }
                assert_eq!(
                    pixel[3], source[3],
                    "selector {selector} must preserve straight alpha"
                );
            }
        }

        // A zero Opacity is the exact identity for every standard blend.
        // This also covers Dissolve, whose gate is never reached at strength 0.
        for mode in 2..=23_u8 {
            let mut pixels = [[0.2_f32, 0.4, 0.6, 0.3]; 1];
            let before = bits_of_slice(&pixels);
            let grade = make([0.0, 0.0], 1, 0.0, 0.0, 2, 0.0, 0.0, fill, 0.0, mode);
            assert!(
                !changed(&mut pixels, 1, 1, &grade),
                "opacity zero must be the identity for blend code {mode}"
            );
            assert_eq!(bits_of_slice(&pixels), before);
        }

        // Fill Only is different: its RGB ignores the destination, while its
        // written alpha is exactly fill.a * coverage * opacity.
        let source = [0.2_f32, 0.4, 0.6, 0.3];
        let mut pixel = [source; 1];
        let grade = make([0.0, 0.0], 1, 0.0, 0.0, 2, 0.0, 0.0, fill, 0.0, 1);
        assert!(changed(&mut pixel, 1, 1, &grade));
        assert_eq!(pixel[0], [fill[0], fill[1], fill[2], 0.0]);

        let mut pixel = [source; 1];
        let grade = make([0.0, 0.0], 1, 0.0, 0.0, 2, 0.0, 0.0, fill, 50.0, 1);
        assert!(changed(&mut pixel, 1, 1, &grade));
        assert_eq!(
            pixel[0],
            [fill[0], fill[1], fill[2], fill[3] * 0.5],
            "Fill Only alpha is fill.a times full coverage times Opacity"
        );
    }

    #[test]
    fn l10_fill_only_discards_uncovered_source_while_standard_blends_keep_it() {
        let fill = [0.2_f32, 0.4, 0.6, 0.5];
        let base = {
            let mut pixels = vec![BLACK; 25];
            pixels[12] = MARKER;
            pixels
        };

        // One matching centre pixel with Antialias gives hard coverage values:
        // centre .25, orthogonal .125, diagonal .0625, all other pixels zero.
        let mut fill_only = base.clone();
        let grade = make([2.0, 2.0], 1, 0.0, 0.0, 1, 0.0, 0.0, fill, 50.0, 1);
        assert!(paint(&mut fill_only, 5, 5, &grade));
        assert_eq!(
            fill_only[12],
            [fill[0], fill[1], fill[2], fill[3] * 0.25 * 0.5],
            "Fill Only centre"
        );
        assert_eq!(
            fill_only[6],
            [fill[0], fill[1], fill[2], fill[3] * (1.0 / 16.0) * 0.5],
            "Fill Only diagonal"
        );
        assert_eq!(
            fill_only[7],
            [fill[0], fill[1], fill[2], fill[3] * 0.125 * 0.5],
            "Fill Only orthogonal neighbour"
        );
        assert_eq!(
            fill_only[0], [0.0; 4],
            "Fill Only clears completely uncovered pixels"
        );
        let filled_count = fill_only
            .iter()
            .filter(|pixel| pixel[0] != 0.0 || pixel[1] != 0.0 || pixel[2] != 0.0)
            .count();
        assert_eq!(filled_count, 9, "the 3x3 antialiased support only");
        for (index, pixel) in fill_only.iter().enumerate() {
            if pixel[0..3] == fill[0..3] && index != 12 && index != 6 && index != 7 {
                assert!(
                    pixel[3] < fill[3] * 0.5,
                    "only the centre, orthogonal and diagonal anchors are asserted explicitly"
                );
            }
        }

        // The same geometry with Normal blends the source toward the fill and
        // leaves uncovered pixels bit-identical, including their alpha.
        let mut normal = base.clone();
        let grade = make([2.0, 2.0], 1, 0.0, 0.0, 1, 0.0, 0.0, fill, 50.0, 2);
        assert!(paint(&mut normal, 5, 5, &grade));
        let centre_strength = 0.25 * 0.5;
        assert_eq!(
            normal[12][3],
            lerp(1.0, fill[3], centre_strength),
            "Normal writes the straight source-to-fill alpha at centre"
        );
        for channel in 0..3 {
            assert_eq!(
                normal[12][channel],
                lerp(MARKER[channel], fill[channel], centre_strength),
                "Normal centre channel {channel}"
            );
            assert_eq!(
                normal[7][channel],
                lerp(BLACK[channel], fill[channel], 0.125 * 0.5),
                "Normal orthogonal channel {channel}"
            );
        }
        assert_eq!(normal[7][3], lerp(1.0, fill[3], 0.125 * 0.5));
        assert_eq!(normal[0], BLACK, "Normal leaves uncovered pixels untouched");
        assert_eq!(
            fill_only[0], [0.0; 4],
            "Fill Only, by contrast, clears uncovered pixels"
        );
        assert_eq!(normal[24], BLACK);
    }

    #[test]
    fn l11_invert_fill_thresholds_before_strokes_and_includes_disconnected_pixels() {
        // Sanity-check the hard-edged helper that the threshold cases below
        // use with an explicit boom: it fills the seed in the colour.
        let mut sanity = [MARKER, BLACK];
        let sanity_grade = hard([0.0, 0.0], 2, 0.0);
        assert!(paint(&mut sanity, 2, 1, &sanity_grade));
        assert_eq!(sanity[0], RED);
        assert_eq!(sanity[1], BLACK);

        // A 5x1 frame with one MARKER. Invert 0/.499 fills the seed only;
        // Invert .5/1 fills the whole complement, including disconnected pixels.
        for (value, inverted) in [(0.0_f32, false), (0.499, false), (0.5, true), (1.0, true)] {
            let mut pixels = [MARKER, BLACK, BLACK, BLACK, BLACK];
            let grade = make([0.0, 0.0], 2, 0.0, 0.0, 2, 0.0, value, RED, 100.0, 1);
            assert!(
                paint(&mut pixels, 5, 1, &grade),
                "invert {value} must repaint the mask"
            );
            for (x, pixel) in pixels.iter().enumerate() {
                let expected = if (x == 0) != inverted { RED } else { [0.0; 4] };
                assert_eq!(*pixel, expected, "invert {value}, x={x}");
            }
        }

        // Inversion is applied to the flooded region before Spread: the
        // complement of the seed spans all three pixels once dilated at reach 1.
        let mut spread = [MARKER, BLACK, BLACK];
        let grade = make([0.0, 0.0], 2, 0.0, 0.0, 3, 1.0, 1.0, RED, 100.0, 1);
        assert!(paint(&mut spread, 3, 1, &grade));
        assert_eq!(
            spread,
            [RED, RED, RED],
            "Invert must happen before Spread, not after it"
        );

        // The complement includes a matching pixel disconnected from the seed.
        let mut complement = [MARKER, BLACK, MARKER, BLACK];
        let grade = make([0.0, 0.0], 2, 0.0, 0.0, 2, 0.0, 1.0, RED, 100.0, 1);
        assert!(paint(&mut complement, 4, 1, &grade));
        assert_eq!(complement[0], [0.0; 4]);
        assert_eq!(complement[1], RED);
        assert_eq!(
            complement[2], RED,
            "inverted fill covers the whole complement, not only the seed component"
        );
        assert_eq!(complement[3], RED);
    }

    #[test]
    fn l12_view_threshold_preview_is_post_blend_grayscale_and_seed_oob_is_diagnostic() {
        let source = [0.0_f32, 0.0, 0.0, 0.3];
        let marker = [0.0_f32, 1.0, 0.0, 0.3];
        let fill = [1.0_f32, 0.4, 0.2, 0.6];
        let mut base = vec![source; 9];
        base[4] = marker;
        let mask = mask_probe(3, 3, &[(1, 1)], 1, 0.0, false);
        assert_eq!(
            mask,
            vec![
                1.0 / 16.0,
                1.0 / 8.0,
                1.0 / 16.0,
                1.0 / 8.0,
                1.0 / 4.0,
                1.0 / 8.0,
                1.0 / 16.0,
                1.0 / 8.0,
                1.0 / 16.0,
            ]
        );
        for view in [0.0_f32, 0.25, 0.5, 1.0] {
            let grade = make([1.0, 1.0], 2, 0.0, view, 1, 0.0, 0.0, fill, 100.0, 2);
            let mut pixels = base.clone();
            assert!(paint(&mut pixels, 3, 3, &grade), "view {view}");
            for index in 0..9 {
                let s = base[index];
                let m = mask[index];
                let rgb = [
                    lerp(s[0], fill[0], m),
                    lerp(s[1], fill[1], m),
                    lerp(s[2], fill[2], m),
                ];
                let expected = if view <= 0.0 {
                    [rgb[0], rgb[1], rgb[2], s[3]]
                } else {
                    [
                        lerp(rgb[0], m, view),
                        lerp(rgb[1], m, view),
                        lerp(rgb[2], m, view),
                        lerp(s[3], 1.0, view),
                    ]
                };
                assert_eq!(pixels[index], expected, "view {view} pixel {index}");
            }
        }

        // View 1 is the opaque grayscale mask (and, at fractional alpha, an
        // opaque diagnostic) even when Fill Only has opacity 0 and transparent
        // fill alpha; it is not a colour blend or an opacity-controlled result.
        let mut diagnostic = base.clone();
        let grade = make(
            [1.0, 1.0],
            2,
            0.0,
            1.0,
            1,
            0.0,
            0.0,
            [0.2, 0.4, 0.6, 0.0],
            0.0,
            1,
        );
        assert!(paint(&mut diagnostic, 3, 3, &grade));
        for (index, pixel) in diagnostic.iter().enumerate() {
            let m = mask[index];
            assert_eq!(*pixel, [m, m, m, 1.0], "View 1 mask pixel {index}");
        }

        // With a non-Fill-Only mode at Opacity 0, View 1 still shows the mask:
        // the preview is deliberately independent of colour blending.
        let mut zero_opacity = base.clone();
        let grade = make([1.0, 1.0], 2, 0.0, 1.0, 1, 0.0, 0.0, fill, 0.0, 2);
        assert!(paint(&mut zero_opacity, 3, 3, &grade));
        for (index, pixel) in zero_opacity.iter().enumerate() {
            let m = mask[index];
            assert_eq!(
                *pixel,
                [m, m, m, 1.0],
                "View 1 mask pixel {index} even at Opacity 0"
            );
        }

        // The seed coordinate is floored, not rounded: [1.9, .9] is pixel [1,0].
        let mut fractional = [BLACK, MARKER, BLACK, BLACK];
        let grade = make([1.9, 0.9], 2, 0.0, 0.0, 2, 0.0, 0.0, RED, 100.0, 1);
        assert!(paint(&mut fractional, 4, 1, &grade));
        assert_eq!(
            fractional,
            [[0.0; 4], RED, [0.0; 4], [0.0; 4]],
            "fractional Fill Point must floor to its pixel"
        );

        // An out-of-bounds seed short-circuits: with View 0 the frame is
        // unchanged and the result is false, even when Invert is enabled.
        for point in [
            [-0.1_f32, 0.0],
            [-1.0, 3.0],
            [2.0, 0.0],
            [0.0, 2.0],
            [f32::MAX, f32::MAX],
            [-f32::MAX, -f32::MAX],
        ] {
            let mut pixels = [source; 4];
            let grade = make(
                [point[0], point[1]],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                RED,
                100.0,
                2,
            );
            assert!(
                !paint(&mut pixels, 2, 2, &grade),
                "out-of-bounds seed {point:?} with View 0"
            );
            assert_eq!(pixels, [source; 4]);
        }
        let mut pixels = [source; 1];
        let grade = make([1.0, 0.0], 1, 0.0, 0.0, 2, 0.0, 1.0, RED, 100.0, 1);
        assert!(
            !paint(&mut pixels, 1, 1, &grade),
            "OOB seed wins over Invert"
        );
        assert_eq!(pixels[0], source);

        // With View > 0 an out-of-bounds seed is the opaque-black diagnostic
        // preview: RGB fades to black and alpha fades to fully opaque. View 0.5
        // is the halfway point for a sample of (.2, .4, .6, .3).
        let mut pixels = [source; 1];
        let grade = make([3.0, 0.0], 1, 0.0, 0.5, 2, 0.0, 0.0, RED, 100.0, 2);
        assert!(paint(&mut pixels, 1, 1, &grade));
        assert_eq!(
            pixels[0],
            [
                lerp(source[0], 0.0, 0.5),
                lerp(source[1], 0.0, 0.5),
                lerp(source[2], 0.0, 0.5),
                lerp(source[3], 1.0, 0.5),
            ]
        );
        let mut pixels = [source; 4];
        let grade = make([3.0, 0.0], 1, 0.0, 1.0, 2, 0.0, 0.0, RED, 100.0, 2);
        assert!(paint(&mut pixels, 2, 2, &grade));
        assert!(pixels.iter().all(|pixel| *pixel == [0.0, 0.0, 0.0, 1.0]));
    }

    #[test]
    fn l13_bounds_overflow_cancellation_and_deterministic_repeatability() {
        let default_grade = PaintBucketGrade::default();

        // Empty frames are a no-op for every degenerate extent encoding.
        for &(width, height) in &[
            (0usize, 0usize),
            (0, 5),
            (5, 0),
            (0, usize::MAX),
            (usize::MAX, 0),
        ] {
            let mut empty: Vec<[f32; 4]> = Vec::new();
            let changed = paint_bucket_frame_f32(&mut empty, width, height, &default_grade)
                .unwrap_or_else(|error| panic!("{width}x{height}: {error}"));
            assert!(!changed, "{width}x{height}");
            assert!(empty.is_empty());
        }

        // A mismatching buffer length and an overflowing extent are rejected
        // before the frame is mutated.
        let source = [0.2_f32, 0.4, 0.6, 0.3];
        let mut short = vec![source; 2];
        let before = bits_of_slice(&short);
        let error = paint_bucket_frame_f32(&mut short, 3, 1, &default_grade).unwrap_err();
        assert!(matches!(error, PaintBucketError::InvalidPixelBuffer));
        assert_eq!(bits_of_slice(&short), before);

        let mut wrong = vec![source; 3];
        let error = paint_bucket_frame_f32(&mut wrong, 2, 2, &default_grade).unwrap_err();
        assert!(matches!(error, PaintBucketError::InvalidPixelBuffer));
        assert_eq!(wrong, vec![source; 3]);

        let mut empty: Vec<[f32; 4]> = Vec::new();
        let error = paint_bucket_frame_f32(&mut empty, usize::MAX, 2, &default_grade).unwrap_err();
        assert!(matches!(error, PaintBucketError::ExtentOverflow));
        let error =
            paint_bucket_frame_f32(&mut empty, usize::MAX, usize::MAX, &default_grade).unwrap_err();
        assert!(matches!(error, PaintBucketError::ExtentOverflow));
        assert!(empty.is_empty());

        // A nontrivial 16x16 frame: a 4..12 square of brighter colour with
        // feathering, a tinted translucent fill and Lighten blending.
        let width = 16_usize;
        let height = 16_usize;
        let mut base = vec![[0.12_f32, 0.24, 0.36, 0.85]; width * height];
        for y in 4..12 {
            for x in 4..12 {
                base[y * width + x] = [0.55_f32, 0.65, 0.75, 0.9];
            }
        }
        let grade = make(
            [8.0, 8.0],
            1,
            50.0,
            0.0,
            2,
            2.0,
            0.0,
            [0.8, 0.2, 0.3, 0.9],
            75.0,
            8,
        );

        let mut first = base.clone();
        let first_changed = paint(&mut first, width, height, &grade);
        let first_bits = bits_of_slice(&first);
        let mut second = base.clone();
        let second_changed = paint(&mut second, width, height, &grade);
        assert_eq!(first_changed, second_changed);
        assert_eq!(
            first_bits,
            bits_of_slice(&second),
            "repeated application must be bit-identical"
        );
        assert!(first_changed, "the sample must exercise a visible change");

        #[derive(Debug)]
        struct Cancel;

        // Count every checkpoint on exactly the same successful evaluation,
        // then make each of them, one at a time, return immediately. Every
        // checkpoint must be reachable and propagate as a Checkpoint error.
        let mut calls = 0_usize;
        let mut allowed = || -> Result<(), Cancel> {
            calls += 1;
            Ok(())
        };
        let mut checked = base.clone();
        let checked_changed =
            apply_paint_bucket_f32_controlled(&mut checked, width, height, &grade, &mut allowed)
                .unwrap();
        let total_checkpoints = calls;
        assert_eq!(checked_changed, first_changed);
        assert_eq!(bits_of_slice(&checked), first_bits);
        assert!(
            total_checkpoints > 1,
            "the sample must cross several cancellation checkpoints"
        );

        for limit in 1..=total_checkpoints {
            let mut pixels = base.clone();
            let mut calls = 0_usize;
            let mut cancel_at = || -> Result<(), Cancel> {
                calls += 1;
                if calls >= limit {
                    Err(Cancel)
                } else {
                    Ok(())
                }
            };
            let result = apply_paint_bucket_f32_controlled(
                &mut pixels,
                width,
                height,
                &grade,
                &mut cancel_at,
            );
            assert!(
                matches!(result, Err(PaintBucketControlledError::Checkpoint(Cancel))),
                "checkpoint {limit} must be reachable and propagate its error"
            );
            assert_eq!(calls, limit, "checkpoint {limit} is the failing call");
            if limit == 1 {
                assert_eq!(
                    bits_of_slice(&pixels),
                    bits_of_slice(&base),
                    "cancelling at the entry checkpoint must leave the frame untouched"
                );
            }
        }

        let mut unrestricted = base.clone();
        let mut all_allowed = || -> Result<(), Cancel> { Ok(()) };
        let result = apply_paint_bucket_f32_controlled(
            &mut unrestricted,
            width,
            height,
            &grade,
            &mut all_allowed,
        );
        assert!(result.is_ok());
        assert_eq!(bits_of_slice(&unrestricted), first_bits);
    }

    fn paint_bucket_compile(
        effect: &crate::EffectNode,
    ) -> std::sync::Arc<crate::CompiledEffectGraph> {
        crate::compile_clip_effect_graph(
            std::slice::from_ref(effect),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("compile supported paint bucket graph")
    }

    fn compiled_paint_bucket_grade(compiled: &crate::CompiledEffectGraph) -> PaintBucketGrade {
        let mut ops = compiled.graph().nodes.iter().filter_map(|node| match &node.kind {
            crate::EffectGraphNodeKind::UnaryEffect { op, .. }
                if matches!(op, crate::EffectRenderOp::PaintBucket { .. }) =>
            {
                match op {
                    crate::EffectRenderOp::PaintBucket { grade } => Some(*grade),
                    _ => None,
                }
            }
            _ => None,
        });
        let op = ops.next().expect("one paint bucket unary op");
        assert!(ops.next().is_none(), "exactly one paint bucket unary op");
        op
    }

    fn set_paint_bucket_number(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        name: &str,
        value: f32,
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id(name).expect("paint bucket parameter id"),
                mondrian_core::PropertyValue::Float(value),
            )
            .unwrap_or_else(|error| panic!("{name}={value} must be accepted: {error:?}"));
    }

    fn set_paint_bucket_option(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        name: &str,
        code: u8,
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id(name).expect("paint bucket parameter id"),
                mondrian_core::PropertyValue::Enum(code.to_string()),
            )
            .unwrap_or_else(|error| panic!("{name}={code} must be accepted: {error:?}"));
    }

    fn set_paint_bucket_point(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        point: [f32; 2],
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id("fill_point").expect("paint bucket parameter id"),
                mondrian_core::PropertyValue::Vec2(glam::Vec2::new(point[0], point[1])),
            )
            .expect("finite fill point must be accepted");
    }

    fn set_paint_bucket_color(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        color: [f32; 4],
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id("color").expect("paint bucket parameter id"),
                mondrian_core::PropertyValue::Color(mondrian_core::Color {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                }),
            )
            .expect("finite color must be accepted");
    }

    fn active_paint_bucket_settings(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
    ) {
        set_paint_bucket_point(effect, effect_type, [0.0, 0.0]);
        set_paint_bucket_option(effect, effect_type, "fill_selector", 1);
        set_paint_bucket_number(effect, effect_type, "tolerance", 255.0);
        set_paint_bucket_number(effect, effect_type, "view_threshold", 0.0);
        set_paint_bucket_option(effect, effect_type, "stroke", 1);
        set_paint_bucket_number(effect, effect_type, "context", 0.0);
        set_paint_bucket_number(effect, effect_type, "invert_fill", 0.0);
        set_paint_bucket_color(effect, effect_type, [0.2, 0.6, 0.3, 0.75]);
        set_paint_bucket_number(effect, effect_type, "opacity", 60.0);
        set_paint_bucket_option(effect, effect_type, "blend_mode", 1);
    }

    fn active_paint_bucket_grade() -> PaintBucketGrade {
        make(
            [0.0, 0.0],
            1,
            255.0,
            0.0,
            1,
            0.0,
            0.0,
            [0.2, 0.6, 0.3, 0.75],
            60.0,
            1,
        )
    }

    #[test]
    fn i01_full_frame_adjustment_dispatch_equals_public_kernel_bits_and_reports_supported() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let active = active_paint_bucket_grade();
        let original = vec![
            [0.12, 0.64, 0.15, 1.0],
            [0.87, 0.25, 0.5, 1.0],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.2, 0.2, 0.2, 1.0],
            [0.3, 0.3, 0.3, 1.0],
            [0.6, 0.6, 0.6, 1.0],
            [0.5, 0.5, 0.5, 1.0],
        ];
        let mut expected = original.clone();
        let expected_changed =
            paint_bucket_frame_f32(&mut expected, 4, 2, &active).expect("supported public kernel");
        let mut actual = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut actual,
            crate::adjustment::EffectRasterRegion::full_frame(4, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::PaintBucket { grade: active },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("full-frame adjustment dispatch");
        assert!(changed);
        assert!(expected_changed);
        assert_eq!(bits_of_slice(&actual), bits_of_slice(&expected));
    }

    #[test]
    fn i02_proper_subregion_is_refused_without_publishing_a_change() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let original = vec![[0.2, 0.4, 0.8, 1.0]; 4];
        let mut region = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut region,
            crate::adjustment::EffectRasterRegion::new(4, 4, 0, 0, 2, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::PaintBucket { grade: PaintBucketGrade::default() },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("proper subregion dispatch must not fail");
        assert!(!changed, "Paint Bucket is admitted only for the full frame");
        assert_eq!(bits_of_slice(&region), bits_of_slice(&original));
    }

    #[test]
    fn i03_compiled_cpu_float32_execution_matches_the_kernel_and_uses_authored_parameters() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
            EffectFrameExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace};

        let effect_type = EffectType::PaintBucket;
        let mut effect = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        active_paint_bucket_settings(&mut effect, &effect_type);
        let compiled = crate::compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect("compile paint bucket");
        let active = active_paint_bucket_grade();
        assert_eq!(compiled_paint_bucket_grade(&compiled), active);

        let pixels = vec![
            [0.12, 0.64, 0.15, 1.0],
            [0.87, 0.25, 0.5, 1.0],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.2, 0.2, 0.2, 1.0],
            [0.3, 0.3, 0.3, 1.0],
            [0.6, 0.6, 0.6, 1.0],
            [0.5, 0.5, 0.5, 1.0],
        ];
        let frame = EffectFloatFrameView::new(
            EffectFrameExtent::new(4, 2),
            EffectValueFormat::new(
                EffectWorkingPrecision::Float32,
                EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        let output = apply_compiled_effect_graph_rgba_f32(frame, &compiled, 0).expect("render");
        let mut expected = pixels.clone();
        let expected_changed =
            paint_bucket_frame_f32(&mut expected, 4, 2, &active).expect("supported grade");
        assert!(expected_changed);
        assert_eq!(bits_of_slice(output.pixels()), bits_of_slice(&expected));
    }

    #[test]
    fn i04_paint_bucket_requires_one_whole_frame_gpu_stage_and_no_auxiliary_input() {
        use crate::{
            EffectGpuPlanBlocker, EffectGpuSpatialPass, EffectGpuStage, EffectGraphNodeKind,
            EffectProcessingBackend, EffectRenderOp, EffectType, EffectWorkingPrecision,
        };
        let effect = crate::instantiate_effect_node(EffectType::PaintBucket).unwrap();
        let compiled = paint_bucket_compile(&effect);
        compiled
            .execution_envelope()
            .admit_single_frame_backend(
                EffectProcessingBackend::Gpu,
                EffectWorkingPrecision::Float32,
            )
            .expect("full-frame GPU admission");

        let node_id = compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::PaintBucket { .. }, ..
                } => Some(node.id),
                _ => None,
            })
            .expect("paint bucket node id");
        for err in [
            crate::lower_effect_graph_to_gpu_plan(&compiled).expect_err("no fused plan"),
            crate::lower_effect_graph_node_to_gpu_point_plan(&compiled, node_id)
                .expect_err("no fused op"),
            crate::lower_effect_graph_nodes_to_gpu_plan(&compiled, &[node_id])
                .expect_err("no fused tail"),
        ] {
            assert!(
                matches!(err,EffectGpuPlanBlocker::UnsupportedOperation{node_id: rejected,op:"paint_bucket"} if rejected==node_id)
            );
        }
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled).unwrap();
        let [EffectGpuStage::Spatial { node_id: actual, pass }] = pipeline.stages() else {
            panic!("one spatial stage required")
        };
        assert_eq!(*actual, node_id);
        assert_eq!(pass.name(), "paint_bucket");
        assert!(
            matches!(pass,EffectGpuSpatialPass::PaintBucket{grade} if *grade==PaintBucketGrade::default())
        );
        assert_eq!(
            (pass.horizontal_halo(), pass.vertical_halo()),
            (u32::MAX, u32::MAX)
        );
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
    }

    #[test]
    fn i05_hash_shape_tags_modes_and_spatial_route_are_stable() {
        use crate::{
            EffectExecutionModes, EffectProcessingBackend, EffectType, EffectWorkingPrecision,
        };

        fn op(grade: PaintBucketGrade) -> crate::EffectRenderOp {
            crate::EffectRenderOp::PaintBucket { grade }
        }
        fn op_hash(op: &crate::EffectRenderOp) -> u64 {
            let mut state = DefaultHasher::new();
            op.hash_signature(&mut state);
            state.finish()
        }

        let base = make(
            [0.0, 0.0],
            1,
            0.0,
            0.0,
            2,
            0.0,
            0.0,
            [1.0, 0.0, 0.0, 1.0],
            100.0,
            2,
        );
        assert_eq!(
            base,
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            )
        );
        let base_op = op(base);
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&base_op),
            179
        );
        let mut expected = DefaultHasher::new();
        179_u8.hash(&mut expected);
        base.hash(&mut expected);
        let mut actual = DefaultHasher::new();
        base_op.hash_signature(&mut actual);
        assert_eq!(actual.finish(), expected.finish());

        let changed_grades = [
            make(
                [1.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                2,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                1.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.25,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                3,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                1.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                1.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [0.5, 0.0, 0.0, 1.0],
                100.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                50.0,
                2,
            ),
            make(
                [0.0, 0.0],
                1,
                0.0,
                0.0,
                2,
                0.0,
                0.0,
                [1.0, 0.0, 0.0, 1.0],
                100.0,
                3,
            ),
        ];
        for (index, changed) in changed_grades.into_iter().enumerate() {
            assert_ne!(base, changed, "field {index} must affect grade identity");
            assert_ne!(
                hash_grade(&base),
                hash_grade(&changed),
                "field {index} must affect grade hash"
            );
            let changed_op = op(changed);
            assert_ne!(
                op_hash(&base_op),
                op_hash(&changed_op),
                "field {index} must affect render-op hash"
            );
            assert_eq!(
                crate::heterogeneous_execution::effect_operation_shape_tag(&changed_op),
                179,
                "all Paint Bucket parameter combinations share the shape tag"
            );
            assert_eq!(
                crate::spatial_pass_for(&changed_op),
                Some(crate::EffectGpuSpatialPass::PaintBucket { grade: changed })
            );
        }

        assert_eq!(
            crate::spatial_pass_for(&base_op),
            Some(crate::EffectGpuSpatialPass::PaintBucket { grade: base })
        );
        let modes = crate::effect_definition(&EffectType::PaintBucket)
            .expect("definition")
            .execution_contract()
            .execution_modes;
        assert_eq!(
            modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        for backend in [
            EffectProcessingBackend::Cpu,
            EffectProcessingBackend::Gpu,
            EffectProcessingBackend::ExternalProcessor,
        ] {
            for precision in [
                EffectWorkingPrecision::NormalizedU8,
                EffectWorkingPrecision::Float16,
                EffectWorkingPrecision::Float32,
            ] {
                let expected_modes = matches!(
                    backend,
                    EffectProcessingBackend::Cpu | EffectProcessingBackend::Gpu
                ) && precision == EffectWorkingPrecision::Float32;
                assert_eq!(
                    modes.contains(backend, precision),
                    expected_modes,
                    "unexpected admission for ({backend:?}, {precision:?})"
                );
            }
        }
        assert!(modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
    }

    #[test]
    fn i06_builtin_registration_taxonomy_and_localized_presentations_include_paint_bucket() {
        use std::collections::BTreeSet;

        use crate::EffectType;

        let effect_type = EffectType::PaintBucket;
        assert_eq!(effect_type.key(), "builtin.paint_bucket");
        assert_eq!(EffectType::from_key("builtin.paint_bucket"), effect_type);
        assert_eq!(effect_type.display_name(), "油漆桶");
        assert_eq!(effect_type.category_path(), vec!["生成器"]);
        assert_eq!(effect_type.property_namespace(), "paint_bucket");
        assert_eq!(
            effect_type.property_path("blend_mode"),
            "effect.paint_bucket.blend_mode"
        );
        let definition = crate::effect_definition(&effect_type).expect("paint bucket definition");
        assert_eq!(definition.key(), "builtin.paint_bucket");
        assert_eq!(definition.display_name(), "油漆桶");
        assert_eq!(definition.category_path(), ["生成器"]);

        let effect =
            crate::instantiate_effect_node(effect_type.clone()).expect("paint bucket node");
        effect
            .validate_author_state()
            .expect("default Paint Bucket author state validates");
        for parameter in [
            "fill_point",
            "fill_selector",
            "tolerance",
            "view_threshold",
            "stroke",
            "context",
            "invert_fill",
            "color",
            "opacity",
            "blend_mode",
        ] {
            let parameter_id =
                effect_type.parameter_id(parameter).expect("stable Paint Bucket parameter id");
            assert_eq!(
                parameter_id.as_str(),
                format!("mondrian.effect.builtin.paint_bucket.{parameter}")
            );
        }
        for (_, property) in effect.properties.iter() {
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("油漆桶")
            );
        }

        let catalog = crate::effect_library_types();
        assert!(catalog.contains(&effect_type));
        let builtins = catalog
            .iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .map(EffectType::key)
            .collect::<BTreeSet<_>>();
        assert_eq!(builtins.len(), crate::EXPECTED_BUILTIN_COUNT);
        assert!(builtins.contains("builtin.paint_bucket"));

        let tree = crate::effect_category_tree();
        let generators =
            tree.iter().find(|node| node.name == "生成器").expect("生成器 category root");
        assert!(generators.effects.contains(&effect_type));
    }

    #[test]
    fn i07_compiler_rejects_tampered_out_of_range_scalar_and_unknown_option_codes() {
        use crate::EffectGraphBuildError;
        use crate::EffectType;

        fn overwrite_static_value(
            value: &mut serde_json::Value,
            parameter_path_suffix: &str,
            replacement: serde_json::Value,
        ) {
            match value {
                serde_json::Value::Object(object) => {
                    let matches_parameter = object
                        .get("descriptor")
                        .and_then(|descriptor| descriptor.get("path"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|path| path.ends_with(parameter_path_suffix));
                    if matches_parameter && object.contains_key("static_value") {
                        object.insert("static_value".to_owned(), replacement);
                        return;
                    }
                    for nested in object.values_mut() {
                        overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
                    }
                }
                serde_json::Value::Array(items) => {
                    for nested in items {
                        overwrite_static_value(nested, parameter_path_suffix, replacement.clone());
                    }
                }
                _ => {}
            }
        }

        let effect_type = EffectType::PaintBucket;
        let compile_effect = |effect: &crate::EffectNode| {
            crate::compile_clip_effect_graph(
                std::slice::from_ref(effect),
                &[],
                mondrian_core::TimelineTime::ZERO,
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
        };
        let clean = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        for (parameter, replacement, needle) in [
            (
                "tolerance",
                serde_json::json!({"Float": 256.0_f32}),
                "tolerance",
            ),
            (
                "fill_selector",
                serde_json::json!({"Enum": "7"}),
                "fill_selector",
            ),
        ] {
            let mut document = serde_json::to_value(&clean).expect("serialize");
            overwrite_static_value(
                &mut document,
                &format!("paint_bucket.{parameter}"),
                replacement,
            );
            let tampered: crate::EffectNode =
                serde_json::from_value(document).expect("reopen tampered node");
            let error = compile_effect(&tampered).expect_err("tampered value must fail closed");
            let matched = matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains(needle)
                        && (reason.contains("outside")
                            || reason.contains("unknown option code")
                            || reason.contains("unknown enum key"))
            );
            assert!(
                matched,
                "{parameter} must be rejected by the compiler with a named reason: {error:?}"
            );
        }
    }

    #[test]
    fn i08_definition_and_compiled_graph_require_full_frame_float32_and_account_for_scratch() {
        use crate::EffectType;
        use crate::{
            EffectDeterminism, EffectExecutionModes, EffectGraphNodeKind, EffectGraphTopology,
            EffectProcessingBackend, EffectResourceLifetime, EffectRoiPropagation,
            EffectStateModel, EffectTemporalInputExtent, EffectWorkingPrecision,
        };

        let effect_type = EffectType::PaintBucket;
        let definition = crate::effect_definition(&effect_type).expect("paint bucket definition");
        let contract = definition.execution_contract();
        assert_eq!(
            contract.execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
        assert_eq!(contract.state_model, EffectStateModel::Stateless);
        assert_eq!(
            contract.temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert_eq!(contract.resource_lifetime, EffectResourceLifetime::Frame);
        assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
        assert!(contract.execution_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));

        let effect = crate::instantiate_effect_node(effect_type).expect("instantiate");
        let compiled = paint_bucket_compile(&effect);
        assert!(!compiled.graph().is_identity());
        assert_eq!(
            compiled_paint_bucket_grade(&compiled),
            PaintBucketGrade::default()
        );
        let envelope = compiled.execution_envelope();
        assert_eq!(envelope.stages().len(), 1);
        assert_eq!(
            envelope.aggregate().execution_modes,
            EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32)
        );
        assert_eq!(
            envelope.aggregate().temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(
            envelope.aggregate().roi_propagation,
            EffectRoiPropagation::FullFrame
        );
        assert!(envelope
            .admit_single_frame_backend(
                EffectProcessingBackend::Cpu,
                EffectWorkingPrecision::Float32
            )
            .is_ok());
        for node in &compiled.graph().nodes {
            if !matches!(node.kind, EffectGraphNodeKind::Source) {
                assert_eq!(
                    compiled.node_execution_modes(node.id),
                    Some(EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32))
                );
                assert!(matches!(node.kind, EffectGraphNodeKind::UnaryEffect { .. }));
            }
        }
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
        let op =
            crate::EffectRenderOp::PaintBucket { grade: compiled_paint_bucket_grade(&compiled) };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 1);
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frame_upper_bound(&op),
            1
        );
        assert!(matches!(
            crate::spatial_pass_for(&op),
            Some(crate::EffectGpuSpatialPass::PaintBucket { .. })
        ));
    }
}
