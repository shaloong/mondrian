//! FLM-01 Film Grain Stage A+B+C+D additive v2 dialect on `builtin.grain`.
//!
//! Fresh `builtin.grain` nodes carry the frozen legacy `amount` and `size`
//! rows plus the 31 Stage-A/B controls of the workbook's Add Grain layout:
//! intensity, grain size, softness, aspect ratio, per-channel strengths and
//! sizes, monochrome, saturation, tint amount/colour, the five blending modes,
//! the triangle tone weights (shadows/midtones/highlights/midpoint), the nine
//! per-channel RGB tonal-balance weights (`*_shadows`, `*_midtones`,
//! `*_highlights`) and the deterministic animation controls
//! (speed/smoothness/seed).
//!
//! Stage C appends the eleven matte/mask controls after `random_seed`:
//! `blend_amount`, `matte_combination`, `matte_blur`, `match_mode`,
//! `match_color`, `match_tolerance`, `match_softness`, `match_invert`,
//! `matte_source`, `matte_channel` and `matte_size`. They are not part of the
//! [`FilmGrainGrade`] kernel or its hash: the builder compiles them into the
//! existing Qualifier / SetMatte(aux Layer) / MaskCombine / MatteFeather /
//! MatteMix graph nodes around the unchanged `FilmGrain` op. With no colour
//! match and no bound mask layer the matte is all black (the Amount control is
//! a matte-white restore toward the original, not a global opacity). A zero
//! `blend_amount` and an identity grain both emit no matte nodes at all.
//!
//! Stage D appends the seven preset and viewer-preview descriptors after
//! `matte_size`: `preset`, `view`, `preview_center`, `preview_width`,
//! `preview_height`, `preview_border` and `preview_border_color`.
//!
//! * `preset` is a real 14-option menu: `none` plus thirteen Mondrian
//!   clean-room film-stock profiles named after the shipped `.grain` headers.
//!   It is **not** Adobe preset data or a host pixel-parity claim: the profile
//!   table only scales the existing grain kernel (`intensity_gain`,
//!   per-channel `strength_gain`, `size_gain`, `pattern_salt`). `none` is the
//!   exact neutral fast path, so Stage-C pixels and hash bytes are unchanged.
//! * `view` (`final` default, `preview`), `preview_center`, `preview_width`,
//!   `preview_height`, `preview_border` and `preview_border_color` are the
//!   viewer-only preview-region controls. In `final` they are validated and
//!   then ignored (no node, no hash, no pixels); only `view = preview` emits
//!   the existing generic `PreviewWindow` graph node after any Stage C
//!   `MatteMix`, which is the same observation path as Denoise/RES-01. The
//!   region never changes Final Output pixels and adds no history read.
//!
//! Additive-v2 landing rule: a fresh bag carries all 51 descriptors (legacy
//! `amount`/`size`, the 31 Stage-A/B keys, the 11 Stage C keys and the 7 Stage
//! D keys). Any Stage D key selects the Stage-D shape, which requires exactly
//! those 51 properties. A bag carrying only legacy + Stage-A/B + Stage C (no
//! Stage D key) is the preserved 44-property Stage-C shape; a bag carrying
//! only the 33 legacy + Stage-A/B descriptors is the preserved Stage-A/B shape
//! and remains valid at its old defaults (no matte nodes). The preserved legacy
//! dialect is any saved subset of the frozen `amount`/`size` pair with no v2
//! key. Partial, mixed, extra, wrong-type, non-finite, out-of-range and
//! unknown-option bags fail closed as `InvalidAuthorState`; nothing is
//! defaulted, clamped or auto-upgraded. The legacy `amount` and `size` are
//! inert in every v2 dialect: they never enter the grade, hash, op or pixels.
//!
//! Legacy bags keep [`crate::adjustment`]'s old `Grain { amount }` op (hash 5,
//! shape 6), its raw RGBA8/CPU/GPU pixels and the legacy point kind 4. Fresh
//! bags emit [`crate::EffectRenderOp::FilmGrain`] (hash/shape tag 197) which is
//! CPU Float32 only, PixelLocal, cost 2, zero frame-owned scratch and has no
//! temporal reads. Fresh default nodes are non-identity.
//!
//! This is a **Mondrian clean-room formula**, not an Adobe/Resolve pixel-parity
//! claim. Every formula, range, default and the fixed `FILM_GRAIN_DEPTH` is a
//! self-chosen bounded product contract. The grain is a deterministic hash
//! lattice sampled in frame-absolute pixel-centre coordinates. The workbook
//! defaults are retained even where a host UI differs (seed capped at 10000,
//! animation speed capped at 1). With the defaults, `intensity = 1`, unit
//! strengths/sizes, white tint and unit tone weights, a pixel receives a
//! modest bounded perturbation of about ±4 % in working scene-linear RGB.
//! Alpha is untouched (straight-alpha discipline); finite HDR and negative RGB
//! are never clamped. A pixel is left byte-for-byte unchanged when any of its
//! RGB/A values is non-finite or when its alpha is not positive.
//!
//! Stage B extends the Stage-A tone weight with the RGB tonal-balance block:
//! for each coloured channel `c`, the balance basis sum
//! `balance_shadows*B_S + balance_midtones*B_M + balance_highlights*B_H`
//! multiplies the shared tone weight `W` into `W_c = W * balance_sum_c`. With
//! all nine balance weights at their default `1`, the balance sum is the
//! partition of unity `B_S + B_M + B_H = 1`, so the default reproduces Stage-A
//! pixels bit-for-bit. `monochrome` ignores the RGB channel-balance block
//! exactly as it ignores RGB strengths, RGB sizes and saturation.
//!
//! Stage C is a disclosed Mondrian clean-room matte/mask contract built from
//! the already-landed RES-01 primitives. Colour matching uses the existing
//! [`GrainColorMatchMode`] coverage contract from the ungraded entering image
//! in working scene-linear RGB; a bound `matte_source` is an external RGBA
//! raster projected through Set Matte's centered/stretched contracts; the two
//! branches combine by Multiply/Screen then optionally feather through the
//! existing AlphaMask-only box blur; finally MatteMix restores the original
//! RGB through `clamp01(matte) * blend_amount/100`. Alpha is never changed by
//! the matte path. No new render op, hash/shape tag, temporal op, GPU lane or
//! renderer/WGSL change is introduced.
//!
//! FLM-01 remains **P1 partial**: Stage D reaches **46/46 workbook rows
//! implemented = 43/43 output-affecting rows + 3/3 viewer-only preview rows**
//! (if "effective" counts output rows only: 43/46 effective, 43/43 output
//! rows). True Match Grain source matching is outside the 46 rows and still
//! uncovered: it needs a new analysis/source primitive (see the design).
//! The preset is clean-room and `FilmGrain` remains CPU Float32 only; there is
//! no AE/Resolve pixel-parity or GPU claim.

use std::hash::{Hash, Hasher};

use mondrian_core::{Color, PropertyValue, TimelineTime, VisualSourceReference};

use crate::noise::{
    noise_hash, noise_sample, NOISE_SALT_BLUE, NOISE_SALT_GREEN, NOISE_SALT_LUMINANCE,
    NOISE_SALT_RED,
};
use crate::{
    EffectColorDomain, EffectColorDomainContract, EffectEvalContext, EffectFrameContext,
    EffectGraphBuildError, EffectGraphBuilderState, EffectGraphNodeId, EffectNode, EffectRenderOp,
    EffectType, EffectValueFormat, EffectWorkingPrecision, GrainColorMatchMode, MaskCombineMode,
    PreparedQualifier, SetMatteChannel,
};

/// Stored key of the frozen legacy Grain strength row.
pub const GRAIN_LEGACY_AMOUNT_PARAMETER: &str = "amount";
/// Stored key of the frozen legacy Grain size row (never read by any builder).
pub const GRAIN_LEGACY_SIZE_PARAMETER: &str = "size";

/// The two frozen legacy property IDs, in legacy schema order.
pub const FILM_GRAIN_LEGACY_PARAMETER_IDS: [&str; 2] =
    [GRAIN_LEGACY_AMOUNT_PARAMETER, GRAIN_LEGACY_SIZE_PARAMETER];

/// The 31 Stage-A/B v2-exclusive stored property IDs, in schema and hash order.
pub const FILM_GRAIN_V2_PARAMETER_IDS: [&str; 31] = [
    "intensity",
    "grain_size",
    "softness",
    "aspect_ratio",
    "red_strength",
    "green_strength",
    "blue_strength",
    "red_size",
    "green_size",
    "blue_size",
    "monochrome",
    "saturation",
    "tint_amount",
    "tint_color",
    "blend_mode",
    "shadows",
    "midtones",
    "highlights",
    "midpoint",
    "red_shadows",
    "red_midtones",
    "red_highlights",
    "green_shadows",
    "green_midtones",
    "green_highlights",
    "blue_shadows",
    "blue_midtones",
    "blue_highlights",
    "animation_speed",
    "animation_smoothly",
    "random_seed",
];

/// The eleven Stage C matte/mask stored property IDs, in schema order.
pub const FILM_GRAIN_STAGE_C_PARAMETER_IDS: [&str; 11] = [
    "blend_amount",
    "matte_combination",
    "matte_blur",
    "match_mode",
    "match_color",
    "match_tolerance",
    "match_softness",
    "match_invert",
    "matte_source",
    "matte_channel",
    "matte_size",
];

/// The seven Stage D preset and viewer-preview stored property IDs, in schema
/// order: the preset menu, the viewing mode and the five preview-region
/// controls. All seven are validated per frame; the five region values are
/// semantically inert unless `view = preview`.
pub const FILM_GRAIN_STAGE_D_PARAMETER_IDS: [&str; 7] = [
    "preset",
    "view",
    "preview_center",
    "preview_width",
    "preview_height",
    "preview_border",
    "preview_border_color",
];

/// Fixed Mondrian grain depth: `delta_c = 0.04 * intensity * gain_c * W * g_c`.
pub const FILM_GRAIN_DEPTH: f32 = 0.04;
/// Fixed fallback frame rate when no `EffectFrameContext` is available.
pub const FILM_GRAIN_FALLBACK_FRAME_RATE: f64 = 24.0;

/// Default `intensity` in `[0, 100]`.
pub const FILM_GRAIN_DEFAULT_INTENSITY: f32 = 1.0;
/// Default `grain_size` in `[0, 10]`.
pub const FILM_GRAIN_DEFAULT_GRAIN_SIZE: f32 = 1.0;
/// Default `softness` in `[0, 10]`.
pub const FILM_GRAIN_DEFAULT_SOFTNESS: f32 = 1.0;
/// Default `aspect_ratio` in `[0, 10]`.
pub const FILM_GRAIN_DEFAULT_ASPECT_RATIO: f32 = 1.0;
/// Default per-channel strength in `[0, 10]`.
pub const FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH: f32 = 1.0;
/// Default per-channel size in `[0, 5]`.
pub const FILM_GRAIN_DEFAULT_CHANNEL_SIZE: f32 = 1.0;
/// Default `saturation` in `[0, 2]`.
pub const FILM_GRAIN_DEFAULT_SATURATION: f32 = 1.0;
/// Default `tint_amount` in `[0, 100]`.
pub const FILM_GRAIN_DEFAULT_TINT_AMOUNT: f32 = 100.0;
/// Default white `tint_color` (neutral because `T_c == 0`).
pub const FILM_GRAIN_DEFAULT_TINT_COLOR: [f32; 3] = [1.0, 1.0, 1.0];
/// Default tone weights for shadows, midtones and highlights, each in `[0, 5]`.
pub const FILM_GRAIN_DEFAULT_TONE_WEIGHT: f32 = 1.0;
/// Default per-channel tonal-balance weight in `[0, 5]` (Stage B).
pub const FILM_GRAIN_DEFAULT_CHANNEL_BALANCE: f32 = 1.0;
/// Default `midpoint` in `[0, 1]`.
pub const FILM_GRAIN_DEFAULT_MIDPOINT: f32 = 0.5;
/// Default `animation_speed` in `[0, 1]`.
pub const FILM_GRAIN_DEFAULT_ANIMATION_SPEED: f32 = 1.0;
/// Default `animation_smoothly` in `[0, 1]`.
pub const FILM_GRAIN_DEFAULT_ANIMATION_SMOOTHLY: f32 = 0.0;
/// Default `random_seed` in `[0, 10000]`.
pub const FILM_GRAIN_DEFAULT_RANDOM_SEED: f32 = 0.0;
/// Default `blend_amount` in `[0, 100]` (0 leaves the grain untouched).
pub const FILM_GRAIN_DEFAULT_BLEND_AMOUNT: f32 = 0.0;
/// Default `matte_blur` in `[0, 100]` pixels.
pub const FILM_GRAIN_DEFAULT_MATTE_BLUR: f32 = 0.0;
/// Default `match_color` RGB in `[0, 1]^3` (neutral mid-grey).
pub const FILM_GRAIN_DEFAULT_MATCH_COLOR: [f32; 3] = [0.5, 0.5, 0.5];
/// Default `match_tolerance` in `[0, 1]`.
pub const FILM_GRAIN_DEFAULT_MATCH_TOLERANCE: f32 = 0.1;
/// Default `match_softness` in `[0, 1]`.
pub const FILM_GRAIN_DEFAULT_MATCH_SOFTNESS: f32 = 0.1;
/// Default `preset`: neutral `none` keeps the Stage-C kernel exactly.
pub const FILM_GRAIN_DEFAULT_PRESET: FilmGrainPreset = FilmGrainPreset::None;
/// Default `view`: `final` renders the full frame and ignores the region.
pub const FILM_GRAIN_DEFAULT_VIEW: FilmGrainView = FilmGrainView::Final;
/// Default preview-window centre in source pixels.
pub const FILM_GRAIN_DEFAULT_PREVIEW_CENTER: [f32; 2] = [128.0, 128.0];
/// Default preview-window width in source pixels.
pub const FILM_GRAIN_DEFAULT_PREVIEW_WIDTH: f32 = 200.0;
/// Default preview-window height in source pixels.
pub const FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT: f32 = 200.0;
/// Default `preview_border`: draw the inward one-pixel box outline.
pub const FILM_GRAIN_DEFAULT_PREVIEW_BORDER: bool = true;
/// Default preview-border colour: opaque white.
pub const FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// Inclusive lower bound of `preview_width`/`preview_height` in source pixels.
pub const FILM_GRAIN_MIN_PREVIEW_SIZE: f32 = 50.0;
/// Inclusive upper bound of `preview_width`/`preview_height` in source pixels.
pub const FILM_GRAIN_MAX_PREVIEW_SIZE: f32 = 1024.0;

/// Upper bound of `intensity`.
pub const FILM_GRAIN_MAX_INTENSITY: f32 = 100.0;
/// Upper bound of `grain_size`.
pub const FILM_GRAIN_MAX_GRAIN_SIZE: f32 = 10.0;
/// Upper bound of `softness`.
pub const FILM_GRAIN_MAX_SOFTNESS: f32 = 10.0;
/// Upper bound of `aspect_ratio`.
pub const FILM_GRAIN_MAX_ASPECT_RATIO: f32 = 10.0;
/// Upper bound of each per-channel strength.
pub const FILM_GRAIN_MAX_CHANNEL_STRENGTH: f32 = 10.0;
/// Upper bound of each per-channel size.
pub const FILM_GRAIN_MAX_CHANNEL_SIZE: f32 = 5.0;
/// Upper bound of `saturation`.
pub const FILM_GRAIN_MAX_SATURATION: f32 = 2.0;
/// Upper bound of `tint_amount`.
pub const FILM_GRAIN_MAX_TINT_AMOUNT: f32 = 100.0;
/// Upper bound of each `tint_color` RGB component.
pub const FILM_GRAIN_MAX_TINT_COLOR: f32 = 1.0;
/// Upper bound of each tone weight (shadows/midtones/highlights).
pub const FILM_GRAIN_MAX_TONE_WEIGHT: f32 = 5.0;
/// Upper bound of each per-channel tonal-balance weight (Stage B).
pub const FILM_GRAIN_MAX_CHANNEL_BALANCE: f32 = 5.0;
/// Upper bound of `midpoint`.
pub const FILM_GRAIN_MAX_MIDPOINT: f32 = 1.0;
/// Upper bound of `animation_speed`.
pub const FILM_GRAIN_MAX_ANIMATION_SPEED: f32 = 1.0;
/// Upper bound of `animation_smoothly`.
pub const FILM_GRAIN_MAX_ANIMATION_SMOOTHLY: f32 = 1.0;
/// Upper bound of `random_seed`.
pub const FILM_GRAIN_MAX_RANDOM_SEED: f32 = 10000.0;
/// Upper bound of `blend_amount`.
pub const FILM_GRAIN_MAX_BLEND_AMOUNT: f32 = 100.0;
/// Upper bound of `matte_blur` in pixels.
pub const FILM_GRAIN_MAX_MATTE_BLUR: f32 = 100.0;
/// Upper bound of each `match_color` RGBA component.
pub const FILM_GRAIN_MAX_MATCH_COLOR: f32 = 1.0;
/// Upper bound of `match_tolerance` and `match_softness`.
pub const FILM_GRAIN_MAX_MATCH_NORMALIZED: f32 = 1.0;

/// The five AE-documented Add Grain blending modes, in documented order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainBlendMode {
    /// Film: strongest in source shadows.
    Film,
    /// Multiply: multiplicative perturbation.
    Multiply,
    /// Add: raw additive perturbation.
    Add,
    /// Screen: headroom-weighted perturbation.
    Screen,
    /// Overlay: strongest in source midtones.
    Overlay,
}

impl FilmGrainBlendMode {
    /// Mondrian default choice (`Film`, the first AE-documented mode).
    pub const DEFAULT: Self = Self::Film;

    /// Every menu entry in documented order.
    pub const ALL: [Self; 5] = [
        Self::Film,
        Self::Multiply,
        Self::Add,
        Self::Screen,
        Self::Overlay,
    ];

    /// The stable menu key stored by the schema.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Film => "film",
            Self::Multiply => "multiply",
            Self::Add => "add",
            Self::Screen => "screen",
            Self::Overlay => "overlay",
        }
    }

    /// The schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Film => "Film",
            Self::Multiply => "Multiply",
            Self::Add => "Add",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
        }
    }

    /// Compact stable tag used by the hash state.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Film => 0,
            Self::Multiply => 1,
            Self::Add => 2,
            Self::Screen => 3,
            Self::Overlay => 4,
        }
    }

    /// Resolves a stored menu key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }
}

/// How the colour-key matte and external layer matte combine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainMatteCombination {
    /// Coverages multiply: `C * L`.
    Multiply,
    /// Coverage screen: `C + (1 - C) * L`.
    Screen,
}

impl FilmGrainMatteCombination {
    /// Mondrian default choice (`Multiply`, the first host option).
    pub const DEFAULT: Self = Self::Multiply;

    /// Every menu entry in host menu order.
    pub const ALL: [Self; 2] = [Self::Multiply, Self::Screen];

    /// Stable persisted menu key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Multiply => "multiply",
            Self::Screen => "screen",
        }
    }

    /// Schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Multiply => "正片叠底",
            Self::Screen => "滤色",
        }
    }

    /// Resolves a persisted menu key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }
}

/// Source channel interpreted by the Stage C layer matte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainMatteChannel {
    /// Premultiplied 0.299/0.587/0.114 luma, not inverted.
    Intensity,
    /// Alpha, not inverted.
    Alpha,
    /// One minus the premultiplied intensity.
    InvertedIntensity,
    /// One minus alpha.
    InvertedAlpha,
}

impl FilmGrainMatteChannel {
    /// Mondrian default choice (`Intensity`, the first host option).
    pub const DEFAULT: Self = Self::Intensity;

    /// Every menu entry in host menu order.
    pub const ALL: [Self; 4] = [
        Self::Intensity,
        Self::Alpha,
        Self::InvertedIntensity,
        Self::InvertedAlpha,
    ];

    /// Stable persisted menu key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Intensity => "intensity",
            Self::Alpha => "alpha",
            Self::InvertedIntensity => "inverted_intensity",
            Self::InvertedAlpha => "inverted_alpha",
        }
    }

    /// Schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Intensity => "强度",
            Self::Alpha => "Alpha",
            Self::InvertedIntensity => "反转强度",
            Self::InvertedAlpha => "反转 Alpha",
        }
    }

    /// Resolves a persisted menu key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }

    /// Set Matte source channel and post-extraction inversion flag.
    #[must_use]
    pub(crate) const fn set_matte_channel(self) -> (SetMatteChannel, bool) {
        match self {
            Self::Intensity => (SetMatteChannel::Luminance, false),
            Self::Alpha => (SetMatteChannel::Alpha, false),
            Self::InvertedIntensity => (SetMatteChannel::Luminance, true),
            Self::InvertedAlpha => (SetMatteChannel::Alpha, true),
        }
    }
}

/// Projection mode for a layer matte whose extent differs from the primary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainMatteSize {
    /// Integer-texel centering; outside the layer is transparent.
    Center,
    /// Bilinear stretch over the primary frame with transparent borders.
    Stretch,
}

impl FilmGrainMatteSize {
    /// Mondrian default choice (`Center`, the first host option).
    pub const DEFAULT: Self = Self::Center;

    /// Every menu entry in host menu order.
    pub const ALL: [Self; 2] = [Self::Center, Self::Stretch];

    /// Stable persisted menu key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Stretch => "stretch",
        }
    }

    /// Schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Center => "居中",
            Self::Stretch => "拉伸以适合",
        }
    }

    /// Resolves a persisted menu key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }
}

/// The 14 selectable Film Grain preset menu entries: neutral `none` plus the
/// thirteen Mondrian clean-room film-stock profiles. The stock keys/labels
/// mirror the shipped `.grain` header titles for product discovery only; no
/// Adobe preset table is loaded or copied, and there is no host-data parity
/// claim. The order is Mondrian's documented order and is persisted by
/// semantic key, never by a numeric host menu code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainPreset {
    /// Neutral preset: exact Stage-C neutral fast path.
    None,
    /// Eastman EXR 50D (5245) profile.
    EastmanExr50d5245,
    /// Eastman Color Neg II 100T (5247) profile.
    EastmanColorNegIi100t5247,
    /// Eastman EXR 100T (5248) profile.
    EastmanExr100t5248,
    /// Eastman Color Neg 100T (5254) profile.
    EastmanColorNeg100t5254,
    /// Kodak Vision 200T (5274) profile.
    KodakVision200t5274,
    /// Kodak Vision 250D (5246) profile.
    KodakVision250d5246,
    /// Kodak Vision 320T (5277) profile.
    KodakVision320t5277,
    /// Eastman Color High Speed Neg 400T (5294) profile.
    EastmanColorHighSpeedNeg400t5294,
    /// Kodak Vision 500T (5279) profile.
    KodakVision500t5279,
    /// Kodak Expression 500T (5284) profile.
    KodakExpression500t5284,
    /// Eastman EXR 500T (5296) profile.
    EastmanExr500t5296,
    /// Kodak Vision 800T (5289) profile.
    KodakVision800t5289,
    /// Kodak SFX 200T profile.
    KodakSfx200t,
}

impl FilmGrainPreset {
    /// Mondrian default (`none`): the exact Stage-C grain grade.
    pub const DEFAULT: Self = Self::None;

    /// Every selectable menu entry in Mondrian display order.
    pub const ALL: [Self; 14] = [
        Self::None,
        Self::EastmanExr50d5245,
        Self::EastmanColorNegIi100t5247,
        Self::EastmanExr100t5248,
        Self::EastmanColorNeg100t5254,
        Self::KodakVision200t5274,
        Self::KodakVision250d5246,
        Self::KodakVision320t5277,
        Self::EastmanColorHighSpeedNeg400t5294,
        Self::KodakVision500t5279,
        Self::KodakExpression500t5284,
        Self::EastmanExr500t5296,
        Self::KodakVision800t5289,
        Self::KodakSfx200t,
    ];

    /// Stable persisted menu key (semantic stock key, never a numeric code).
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EastmanExr50d5245 => "eastman_exr_50d_5245",
            Self::EastmanColorNegIi100t5247 => "eastman_color_neg_ii_100t_5247",
            Self::EastmanExr100t5248 => "eastman_exr_100t_5248",
            Self::EastmanColorNeg100t5254 => "eastman_color_neg_100t_5254",
            Self::KodakVision200t5274 => "kodak_vision_200t_5274",
            Self::KodakVision250d5246 => "kodak_vision_250d_5246",
            Self::KodakVision320t5277 => "kodak_vision_320t_5277",
            Self::EastmanColorHighSpeedNeg400t5294 => "eastman_color_high_speed_neg_400t_5294",
            Self::KodakVision500t5279 => "kodak_vision_500t_5279",
            Self::KodakExpression500t5284 => "kodak_expression_500t_5284",
            Self::EastmanExr500t5296 => "eastman_exr_500t_5296",
            Self::KodakVision800t5289 => "kodak_vision_800t_5289",
            Self::KodakSfx200t => "kodak_sfx_200t",
        }
    }

    /// Schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::None => "无",
            Self::EastmanExr50d5245 => "Eastman EXR 50D (5245)",
            Self::EastmanColorNegIi100t5247 => "Eastman Color Neg II 100T (5247)",
            Self::EastmanExr100t5248 => "Eastman EXR 100T (5248)",
            Self::EastmanColorNeg100t5254 => "Eastman Color Neg 100T (5254)",
            Self::KodakVision200t5274 => "Kodak Vision 200T (5274)",
            Self::KodakVision250d5246 => "Kodak Vision 250D (5246)",
            Self::KodakVision320t5277 => "Kodak Vision 320T (5277)",
            Self::EastmanColorHighSpeedNeg400t5294 => "Eastman Color High Speed Neg 400T (5294)",
            Self::KodakVision500t5279 => "Kodak Vision 500T (5279)",
            Self::KodakExpression500t5284 => "Kodak Expression 500T (5284)",
            Self::EastmanExr500t5296 => "Eastman EXR 500T (5296)",
            Self::KodakVision800t5289 => "Kodak Vision 800T (5289)",
            Self::KodakSfx200t => "Kodak SFX 200T",
        }
    }

    /// Compact stable tag used by the profile salt and the preset hash bytes.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::EastmanExr50d5245 => 1,
            Self::EastmanColorNegIi100t5247 => 2,
            Self::EastmanExr100t5248 => 3,
            Self::EastmanColorNeg100t5254 => 4,
            Self::KodakVision200t5274 => 5,
            Self::KodakVision250d5246 => 6,
            Self::KodakVision320t5277 => 7,
            Self::EastmanColorHighSpeedNeg400t5294 => 8,
            Self::KodakVision500t5279 => 9,
            Self::KodakExpression500t5284 => 10,
            Self::EastmanExr500t5296 => 11,
            Self::KodakVision800t5289 => 12,
            Self::KodakSfx200t => 13,
        }
    }

    /// Resolves a stored menu key. Unknown keys never default.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| preset.as_key() == key)
    }

    /// The Mondrian clean-room grain profile for this preset.
    ///
    /// `none` is exactly neutral: unit gains and a zero pattern salt, so the
    /// kernel's neutral fast path reproduces Stage-C pixels bit-for-bit. Every
    /// stock scales the existing lattice kernel only: `intensity_gain` and the
    /// per-channel `strength_gain` scale amplitudes, `size_gain` scales the
    /// lattice cell size, and `pattern_salt` (`index * 0x9E37_79B9`) shifts the
    /// hash lattice pattern. These are Mondrian-authored profile values, not
    /// Adobe `.grain` data and not a host-parity claim.
    #[must_use]
    pub const fn profile(self) -> FilmGrainPresetProfile {
        let (intensity_gain, strength_gain, size_gain) = match self {
            Self::None => (1.0, [1.0, 1.0, 1.0], 1.0),
            Self::EastmanExr50d5245 => (0.72, [0.70, 0.81, 1.49], 1.46),
            Self::EastmanColorNegIi100t5247 => (1.28, [0.76, 0.98, 1.26], 1.47),
            Self::EastmanExr100t5248 => (0.93, [1.19, 0.54, 1.27], 1.44),
            Self::EastmanColorNeg100t5254 => (0.55, [1.24, 0.54, 1.23], 2.39),
            Self::KodakVision200t5274 => (0.84, [0.67, 0.87, 1.47], 1.52),
            Self::KodakVision250d5246 => (0.92, [1.27, 0.82, 0.91], 1.43),
            Self::KodakVision320t5277 => (1.00, [0.79, 0.76, 1.45], 1.57),
            Self::EastmanColorHighSpeedNeg400t5294 => (0.98, [0.81, 0.84, 1.35], 1.45),
            Self::KodakVision500t5279 => (1.41, [0.91, 0.66, 1.44], 1.54),
            Self::KodakExpression500t5284 => (1.11, [0.62, 0.87, 1.51], 1.67),
            Self::EastmanExr500t5296 => (1.53, [0.85, 0.89, 1.27], 1.43),
            Self::KodakVision800t5289 => (1.42, [0.85, 0.81, 1.34], 1.59),
            Self::KodakSfx200t => (1.14, [1.03, 0.71, 1.26], 1.42),
        };
        FilmGrainPresetProfile {
            intensity_gain,
            strength_gain,
            size_gain,
            pattern_salt: (self.as_u8() as u32).wrapping_mul(0x9E37_79B9),
        }
    }
}

/// One Mondrian clean-room grain-stock profile multiplied into the existing
/// lattice kernel. Values are authored for Mondrian; they are not Adobe
/// `.grain` tables and make no host-parity claim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrainPresetProfile {
    /// Multiplier on the authored `intensity`.
    pub intensity_gain: f32,
    /// Per-channel multiplier on the authored RGB strengths (ignored under monochrome).
    pub strength_gain: [f32; 3],
    /// Multiplier on the lattice cell base `(1 + grain_size)`.
    pub size_gain: f32,
    /// Additive salt applied to the R/G/B (or shared luma) lattice salt.
    pub pattern_salt: u32,
}

/// The two Film Grain viewing modes. `final` renders the full-frame result and
/// ignores every preview-region value; `preview` observes the authored
/// source-pixel rectangle over the processed output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilmGrainView {
    /// Full-frame final output (the default); preview controls are inert.
    Final,
    /// Viewer comparison window over the final processed picture.
    Preview,
}

impl FilmGrainView {
    /// Mondrian default (`final`): Stage-C output is unchanged.
    pub const DEFAULT: Self = Self::Final;

    /// Every menu entry in Mondrian display order.
    pub const ALL: [Self; 2] = [Self::Final, Self::Preview];

    /// Stable persisted menu key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Preview => "preview",
        }
    }

    /// Schema-owned fallback caption (localized copy lives in FTL).
    #[must_use]
    pub const fn caption(self) -> &'static str {
        match self {
            Self::Final => "最终输出",
            Self::Preview => "预览",
        }
    }

    /// Resolves a stored menu key. Unknown keys never default.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.as_key() == key)
    }
}

/// The 31 authored Stage-A/B controls exactly as declared by the workbook.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrainParameters {
    /// Grain amplitude in `[0, 100]`.
    pub intensity: f32,
    /// Lattice cell base size in `[0, 10]` (`base = 1 + grain_size` px).
    pub grain_size: f32,
    /// Interpolation curvature in `[0, 10]` (0 linear, 10 quintic smootherstep).
    pub softness: f32,
    /// Lattice anisotropy in `[0, 10]` (`a = 0.25 + 0.75 * aspect_ratio`).
    pub aspect_ratio: f32,
    /// Red field amplitude in `[0, 10]` (ignored when `monochrome`).
    pub red_strength: f32,
    /// Green field amplitude in `[0, 10]` (ignored when `monochrome`).
    pub green_strength: f32,
    /// Blue field amplitude in `[0, 10]` (ignored when `monochrome`).
    pub blue_strength: f32,
    /// Red lattice size factor in `[0, 5]` (ignored when `monochrome`).
    pub red_size: f32,
    /// Green lattice size factor in `[0, 5]` (ignored when `monochrome`).
    pub green_size: f32,
    /// Blue lattice size factor in `[0, 5]` (ignored when `monochrome`).
    pub blue_size: f32,
    /// One shared luma lattice instead of three coloured lattices.
    pub monochrome: bool,
    /// Chroma scaling in `[0, 2]` (1 keeps the field chroma as sampled).
    pub saturation: f32,
    /// Tint strength in `[0, 100]` (percent).
    pub tint_amount: f32,
    /// Tint colour RGB in `[0, 1]^3`; white is neutral.
    pub tint_color: [f32; 3],
    /// Per-channel blend equation selector.
    pub blend_mode: FilmGrainBlendMode,
    /// Source-shadow tone weight in `[0, 5]`.
    pub shadows: f32,
    /// Source-midtones tone weight in `[0, 5]`.
    pub midtones: f32,
    /// Source-highlights tone weight in `[0, 5]`.
    pub highlights: f32,
    /// Tone weight split point in `[0, 1]`.
    pub midpoint: f32,
    /// Red source-shadow tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub red_shadows: f32,
    /// Red source-midtones tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub red_midtones: f32,
    /// Red source-highlights tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub red_highlights: f32,
    /// Green source-shadow tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub green_shadows: f32,
    /// Green source-midtones tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub green_midtones: f32,
    /// Green source-highlights tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub green_highlights: f32,
    /// Blue source-shadow tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub blue_shadows: f32,
    /// Blue source-midtones tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub blue_midtones: f32,
    /// Blue source-highlights tonal-balance weight in `[0, 5]` (Stage B, ignored when `monochrome`).
    pub blue_highlights: f32,
    /// Animation rate in `[0, 1]`; `0` freezes the pattern.
    pub animation_speed: f32,
    /// Inter-sample fade weight in `[0, 1]`; `0` holds the current lattice.
    pub animation_smoothly: f32,
    /// Integer-valued random seed in `[0, 10000]` (rounded at build).
    pub random_seed: f32,
}

impl Default for FilmGrainParameters {
    fn default() -> Self {
        Self {
            intensity: FILM_GRAIN_DEFAULT_INTENSITY,
            grain_size: FILM_GRAIN_DEFAULT_GRAIN_SIZE,
            softness: FILM_GRAIN_DEFAULT_SOFTNESS,
            aspect_ratio: FILM_GRAIN_DEFAULT_ASPECT_RATIO,
            red_strength: FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            green_strength: FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            blue_strength: FILM_GRAIN_DEFAULT_CHANNEL_STRENGTH,
            red_size: FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            green_size: FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            blue_size: FILM_GRAIN_DEFAULT_CHANNEL_SIZE,
            monochrome: false,
            saturation: FILM_GRAIN_DEFAULT_SATURATION,
            tint_amount: FILM_GRAIN_DEFAULT_TINT_AMOUNT,
            tint_color: FILM_GRAIN_DEFAULT_TINT_COLOR,
            blend_mode: FilmGrainBlendMode::DEFAULT,
            shadows: FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            midtones: FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            highlights: FILM_GRAIN_DEFAULT_TONE_WEIGHT,
            midpoint: FILM_GRAIN_DEFAULT_MIDPOINT,
            red_shadows: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            red_midtones: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            red_highlights: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            green_shadows: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            green_midtones: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            green_highlights: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            blue_shadows: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            blue_midtones: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            blue_highlights: FILM_GRAIN_DEFAULT_CHANNEL_BALANCE,
            animation_speed: FILM_GRAIN_DEFAULT_ANIMATION_SPEED,
            animation_smoothly: FILM_GRAIN_DEFAULT_ANIMATION_SMOOTHLY,
            random_seed: FILM_GRAIN_DEFAULT_RANDOM_SEED,
        }
    }
}

/// The eleven validated Stage C matte/mask controls for one frame.
///
/// These values do not enter [`FilmGrainGrade`] or its hash. The builder turns
/// them into existing matte nodes around the unchanged grain op; the defaults
/// compose to an inert all-black matte with `blend_amount = 0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrainStageC {
    /// Percentage of the original RGB restored through matte-white coverage, `[0, 100]`.
    pub blend_amount: f32,
    /// Multiply or Screen when both the colour-key matte and layer matte exist.
    pub matte_combination: FilmGrainMatteCombination,
    /// Final AlphaMask box-feather radius in output pixels, `[0, 100]`.
    pub matte_blur: f32,
    /// Colour-key matching criterion; `Off` omits the branch.
    pub match_mode: GrainColorMatchMode,
    /// Matching colour RGB in `[0, 1]^3` (the stored alpha is validated and ignored).
    pub match_color: [f32; 3],
    /// Inclusive colour-distance tolerance in `[0, 1]`.
    pub match_tolerance: f32,
    /// Soft transition width in `[0, 1]`.
    pub match_softness: f32,
    /// Invert the colour-match coverage after matching.
    pub match_invert: bool,
    /// Bound external RGBA layer reference, or `Unbound` to omit the branch.
    pub matte_source: VisualSourceReference,
    /// Channel interpreted from the projected layer raster.
    pub matte_channel: FilmGrainMatteChannel,
    /// Centered or stretched projection of a differently sized layer.
    pub matte_size: FilmGrainMatteSize,
}

impl Default for FilmGrainStageC {
    fn default() -> Self {
        Self {
            blend_amount: FILM_GRAIN_DEFAULT_BLEND_AMOUNT,
            matte_combination: FilmGrainMatteCombination::DEFAULT,
            matte_blur: FILM_GRAIN_DEFAULT_MATTE_BLUR,
            match_mode: GrainColorMatchMode::Rgb,
            match_color: FILM_GRAIN_DEFAULT_MATCH_COLOR,
            match_tolerance: FILM_GRAIN_DEFAULT_MATCH_TOLERANCE,
            match_softness: FILM_GRAIN_DEFAULT_MATCH_SOFTNESS,
            match_invert: false,
            matte_source: VisualSourceReference::Unbound,
            matte_channel: FilmGrainMatteChannel::DEFAULT,
            matte_size: FilmGrainMatteSize::DEFAULT,
        }
    }
}

impl FilmGrainStageC {
    /// Whether a colour-key or layer matte branch would be built when the
    /// amount is positive. False means the matte is all black and Amount is inert.
    #[must_use]
    pub const fn has_matte_branch(&self) -> bool {
        !matches!(self.match_mode, GrainColorMatchMode::Off)
            || !matches!(self.matte_source, VisualSourceReference::Unbound)
    }

    /// Unit MatteMix amount derived from the percentage control.
    #[must_use]
    pub const fn mix_amount(&self) -> f32 {
        self.blend_amount / 100.0
    }
}

/// The seven validated Stage D preset and viewer-preview controls for one
/// frame.
///
/// These values never enter [`FilmGrainGrade`] or its hash. The builder uses
/// `preset` to scale the grade it was compiled with; `view` and the compiled
/// preview window only add the existing `PreviewWindow` comparison node when
/// `view = preview`. In `view = final` the centre/size/border values are
/// validated (fail closed) and then ignored, so Final Output identity and
/// pixels do not depend on them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrainStageD {
    /// Selected clean-room preset (`none` keeps the Stage-C grade).
    pub preset: FilmGrainPreset,
    /// `final` ignores the region; `preview` emits the comparison node.
    pub view: FilmGrainView,
    /// Preview rectangle centre in source pixels.
    pub center: [f32; 2],
    /// Preview rectangle width in source pixels, `50..=1024`.
    pub width: f32,
    /// Preview rectangle height in source pixels, `50..=1024`.
    pub height: f32,
    /// Validated RGBA border when `preview_border` is true, else `[0; 4]`.
    pub border: [f32; 4],
}

impl Default for FilmGrainStageD {
    fn default() -> Self {
        Self {
            preset: FILM_GRAIN_DEFAULT_PRESET,
            view: FILM_GRAIN_DEFAULT_VIEW,
            center: FILM_GRAIN_DEFAULT_PREVIEW_CENTER,
            width: FILM_GRAIN_DEFAULT_PREVIEW_WIDTH,
            height: FILM_GRAIN_DEFAULT_PREVIEW_HEIGHT,
            border: FILM_GRAIN_DEFAULT_PREVIEW_BORDER_COLOR,
        }
    }
}

/// Legacy/Stage-A/B/Stage-C/Stage-D structural classification of a
/// `builtin.grain` bag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilmGrainDialect {
    /// The frozen `amount`/`size` subset: old `Grain { amount }` op.
    Legacy,
    /// The preserved complete 33-property legacy + Stage-A/B bag: the additive
    /// `FilmGrain` op with no matte nodes.
    StageAb,
    /// The preserved complete 44-property Stage-C bag: the additive `FilmGrain`
    /// op plus optional Stage C matte/mask graph nodes.
    StageC,
    /// The complete 51-property fresh bag: Stage C plus the Stage D preset and
    /// viewer-preview controls.
    StageD,
}

/// Why Film Grain v2 controls or a frame could not be accepted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FilmGrainError {
    /// The parameter is NaN or infinite.
    #[error("Film Grain parameter `{parameter}` must be finite")]
    NonFinite {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The parameter carries a value type other than its declared one.
    #[error("Film Grain parameter `{parameter}` has an unsupported value type")]
    WrongType {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The validated parameter left its inclusive hard range.
    #[error("Film Grain parameter `{parameter}` is outside its declared range")]
    OutOfRange {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored menu key is not one of that parameter's supported options.
    #[error("Film Grain parameter `{parameter}` has unknown option `{key}`")]
    UnknownOption {
        /// Parameter identifier.
        parameter: &'static str,
        /// The unrecognized stored menu key.
        key: String,
    },
    /// A stored VisualSource value is present but is not a valid static source binding.
    #[error("Film Grain parameter `{parameter}` is not a valid visual source")]
    InvalidVisualSource {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// A complete fresh v2 bag is missing a key.
    #[error("Film Grain bag is missing parameter `{parameter}`")]
    MissingParameter {
        /// Parameter identifier.
        parameter: &'static str,
    },
    /// The stored bag is not a legacy subset, the complete Stage-A/B bag, the
    /// complete Stage-C bag or the complete fresh Stage-D bag.
    #[error(
        "Film Grain bag must be a legacy amount/size subset, the complete 33-property Stage-A/B bag, the complete 44-property Stage-C bag, or the complete fresh 51-property v2 bag"
    )]
    MixedDialect,
    /// Film Grain controls were requested for a different effect type.
    #[error("Film Grain controls may only be evaluated on builtin.grain")]
    WrongEffectType,
    /// The frame coordinate (or its compiled animation time) is not finite.
    #[error("Film Grain frame coordinate and compiled animation time must be finite")]
    NonFiniteFrameCoordinate,
    /// Frame dimensions are zero, overflowed, or do not match the pixel buffer.
    #[error(
        "Film Grain frame dimensions must be positive, non-overflowing and match the pixel buffer"
    )]
    FrameDimensions,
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
/// are [`FilmGrainError::NonFinite`] and never misreported as out of range.
fn validate_parameter(
    parameter: &'static str,
    value: f32,
    minimum: f32,
    maximum: f32,
) -> Result<f32, FilmGrainError> {
    if !value.is_finite() {
        return Err(FilmGrainError::NonFinite { parameter });
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(FilmGrainError::OutOfRange { parameter });
    }
    Ok(canonical_zero(value))
}

/// A validated, canonical Film Grain Stage-A/B grade compiled for one frame.
///
/// Besides the canonical 31 parameters (with the rounded seed), it stores only
/// the selected preset, the compiled per-frame sample indices `k`/`k+1` and the
/// interpolation weight `w`; no raw time, RNG state or temporal history is
/// retained.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrainGrade {
    parameters: FilmGrainParameters,
    preset: FilmGrainPreset,
    seed: u32,
    sample_index: i64,
    next_sample_index: i64,
    blend_weight: f32,
}

impl FilmGrainGrade {
    /// Validates and compiles one Film Grain Stage-A/B grade for `frame_coordinate`
    /// with the neutral `none` preset (the Stage-C grade exactly).
    ///
    /// Validation is fixed-order over the 31 parameters: finiteness first, then
    /// the inclusive hard range. `random_seed` is validated in `[0, 10000]` and
    /// then rounded to the nearest integer (half away from zero); the canonical
    /// grade stores the rounded seed and the integer is what enters the hash.
    /// The animation time is compiled from the exact frame coordinate:
    /// `u = (speed <= 0) ? 0 : frame_coordinate * speed`, `k = floor(u)`
    /// saturated to `i64`, `f = frac(u)` in `[0, 1)` and `w = smoothly * f`.
    /// `animation_speed = 0` therefore freezes `k = 0, f = 0, w = 0`.
    ///
    /// # Errors
    ///
    /// Returns [`FilmGrainError::NonFinite`], [`FilmGrainError::OutOfRange`] or
    /// [`FilmGrainError::NonFiniteFrameCoordinate`] naming the failing input.
    pub fn new(
        parameters: FilmGrainParameters,
        frame_coordinate: f64,
    ) -> Result<Self, FilmGrainError> {
        Self::new_with_preset(parameters, FilmGrainPreset::None, frame_coordinate)
    }

    /// Validates and compiles one Film Grain Stage-A/B grade for
    /// `frame_coordinate` with an explicit clean-room preset profile.
    ///
    /// The preset only tags the validated grade with the selected profile;
    /// the 31 authored controls are never overwritten. `none` is stored as
    /// [`FilmGrainPreset::None`] and leaves every kernel and hash byte
    /// identical to [`Self::new`]. Any non-`none` preset adds its profile
    /// fields to the hash and scales the kernel through `intensity_gain`,
    /// `strength_gain`, `size_gain` and `pattern_salt`.
    ///
    /// # Errors
    ///
    /// Returns [`FilmGrainError::NonFinite`], [`FilmGrainError::OutOfRange`] or
    /// [`FilmGrainError::NonFiniteFrameCoordinate`] naming the failing input.
    pub fn new_with_preset(
        parameters: FilmGrainParameters,
        preset: FilmGrainPreset,
        frame_coordinate: f64,
    ) -> Result<Self, FilmGrainError> {
        let intensity = validate_parameter(
            "intensity",
            parameters.intensity,
            0.0,
            FILM_GRAIN_MAX_INTENSITY,
        )?;
        let grain_size = validate_parameter(
            "grain_size",
            parameters.grain_size,
            0.0,
            FILM_GRAIN_MAX_GRAIN_SIZE,
        )?;
        let softness = validate_parameter(
            "softness",
            parameters.softness,
            0.0,
            FILM_GRAIN_MAX_SOFTNESS,
        )?;
        let aspect_ratio = validate_parameter(
            "aspect_ratio",
            parameters.aspect_ratio,
            0.0,
            FILM_GRAIN_MAX_ASPECT_RATIO,
        )?;
        let red_strength = validate_parameter(
            "red_strength",
            parameters.red_strength,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        )?;
        let green_strength = validate_parameter(
            "green_strength",
            parameters.green_strength,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        )?;
        let blue_strength = validate_parameter(
            "blue_strength",
            parameters.blue_strength,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_STRENGTH,
        )?;
        let red_size = validate_parameter(
            "red_size",
            parameters.red_size,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        )?;
        let green_size = validate_parameter(
            "green_size",
            parameters.green_size,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        )?;
        let blue_size = validate_parameter(
            "blue_size",
            parameters.blue_size,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_SIZE,
        )?;
        let saturation = validate_parameter(
            "saturation",
            parameters.saturation,
            0.0,
            FILM_GRAIN_MAX_SATURATION,
        )?;
        let tint_amount = validate_parameter(
            "tint_amount",
            parameters.tint_amount,
            0.0,
            FILM_GRAIN_MAX_TINT_AMOUNT,
        )?;
        let tint_color = [
            validate_parameter(
                "tint_color",
                parameters.tint_color[0],
                0.0,
                FILM_GRAIN_MAX_TINT_COLOR,
            )?,
            validate_parameter(
                "tint_color",
                parameters.tint_color[1],
                0.0,
                FILM_GRAIN_MAX_TINT_COLOR,
            )?,
            validate_parameter(
                "tint_color",
                parameters.tint_color[2],
                0.0,
                FILM_GRAIN_MAX_TINT_COLOR,
            )?,
        ];
        let shadows = validate_parameter(
            "shadows",
            parameters.shadows,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        )?;
        let midtones = validate_parameter(
            "midtones",
            parameters.midtones,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        )?;
        let highlights = validate_parameter(
            "highlights",
            parameters.highlights,
            0.0,
            FILM_GRAIN_MAX_TONE_WEIGHT,
        )?;
        let midpoint = validate_parameter(
            "midpoint",
            parameters.midpoint,
            0.0,
            FILM_GRAIN_MAX_MIDPOINT,
        )?;
        let red_shadows = validate_parameter(
            "red_shadows",
            parameters.red_shadows,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let red_midtones = validate_parameter(
            "red_midtones",
            parameters.red_midtones,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let red_highlights = validate_parameter(
            "red_highlights",
            parameters.red_highlights,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let green_shadows = validate_parameter(
            "green_shadows",
            parameters.green_shadows,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let green_midtones = validate_parameter(
            "green_midtones",
            parameters.green_midtones,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let green_highlights = validate_parameter(
            "green_highlights",
            parameters.green_highlights,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let blue_shadows = validate_parameter(
            "blue_shadows",
            parameters.blue_shadows,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let blue_midtones = validate_parameter(
            "blue_midtones",
            parameters.blue_midtones,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let blue_highlights = validate_parameter(
            "blue_highlights",
            parameters.blue_highlights,
            0.0,
            FILM_GRAIN_MAX_CHANNEL_BALANCE,
        )?;
        let animation_speed = validate_parameter(
            "animation_speed",
            parameters.animation_speed,
            0.0,
            FILM_GRAIN_MAX_ANIMATION_SPEED,
        )?;
        let animation_smoothly = validate_parameter(
            "animation_smoothly",
            parameters.animation_smoothly,
            0.0,
            FILM_GRAIN_MAX_ANIMATION_SMOOTHLY,
        )?;
        let random_seed = validate_parameter(
            "random_seed",
            parameters.random_seed,
            0.0,
            FILM_GRAIN_MAX_RANDOM_SEED,
        )?;
        let seed = random_seed.round() as u32;

        if !frame_coordinate.is_finite() {
            return Err(FilmGrainError::NonFiniteFrameCoordinate);
        }
        // `u` is either exactly zero (frozen) or the frame coordinate scaled by
        // the bounded speed in [0, 1]; it cannot overflow for finite inputs, but
        // keep the explicit finiteness guard so a future range change fails safe.
        let u = if animation_speed <= 0.0 {
            0.0
        } else {
            frame_coordinate * f64::from(animation_speed)
        };
        if !u.is_finite() {
            return Err(FilmGrainError::NonFiniteFrameCoordinate);
        }
        // `k = floor(u)` saturated to i64; `f` always stays the fractional part
        // in [0, 1), even if the index saturates at the extreme coordinates.
        let floor_u = u.floor();
        let sample_index = floor_u as i64;
        let next_sample_index = sample_index.wrapping_add(1);
        let fraction = (u - floor_u).clamp(0.0, 1.0) as f32;
        let blend_weight = animation_smoothly * fraction;

        Ok(Self {
            parameters: FilmGrainParameters {
                intensity,
                grain_size,
                softness,
                aspect_ratio,
                red_strength,
                green_strength,
                blue_strength,
                red_size,
                green_size,
                blue_size,
                monochrome: parameters.monochrome,
                saturation,
                tint_amount,
                tint_color,
                blend_mode: parameters.blend_mode,
                shadows,
                midtones,
                highlights,
                midpoint,
                red_shadows,
                red_midtones,
                red_highlights,
                green_shadows,
                green_midtones,
                green_highlights,
                blue_shadows,
                blue_midtones,
                blue_highlights,
                animation_speed,
                animation_smoothly,
                random_seed: seed as f32,
            },
            preset,
            seed,
            sample_index,
            next_sample_index,
            blend_weight,
        })
    }

    /// The canonical validated parameters (with the rounded seed).
    #[must_use]
    pub const fn parameters(&self) -> &FilmGrainParameters {
        &self.parameters
    }

    /// The selected clean-room stock preset (`none` for a Stage-C grade).
    #[must_use]
    pub const fn preset(&self) -> FilmGrainPreset {
        self.preset
    }

    /// The quantized integer random seed in `[0, 10000]`.
    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    /// The compiled first lattice sample index `k = floor(u)`.
    #[must_use]
    pub const fn sample_index(&self) -> i64 {
        self.sample_index
    }

    /// The compiled next lattice sample index `k + 1` (two's-complement wrap).
    #[must_use]
    pub const fn next_sample_index(&self) -> i64 {
        self.next_sample_index
    }

    /// The compiled fade weight `w = animation_smoothly * frac(u)` in `[0, 1]`.
    #[must_use]
    pub const fn blend_weight(&self) -> f32 {
        self.blend_weight
    }

    /// Whether the configuration leaves every pixel untouched.
    ///
    /// Exact, no tolerance: `intensity == 0`; all three tone weights zero; or,
    /// with `monochrome` off, every coloured channel is inert because its RGB
    /// strength is zero or all three of its channel-balance weights are zero.
    /// With the default unit balance weights this reduces to the Stage-A rule
    /// (`intensity == 0`, all three strengths zero, or all three global tone
    /// weights zero). A zero animation speed, zero tint amount and an invisible
    /// tint still render because they only shape an otherwise active
    /// perturbation; `monochrome` ignores channel balance and RGB strengths.
    /// Every clean-room preset profile has positive gains, so the preset never
    /// turns an otherwise active grade into the identity (and `none` is the
    /// neutral default).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        let p = &self.parameters;
        if p.intensity <= 0.0 || (p.shadows == 0.0 && p.midtones == 0.0 && p.highlights == 0.0) {
            return true;
        }
        if p.monochrome {
            return false;
        }
        let channel_balance_is_zero = |shadows: f32, midtones: f32, highlights: f32| {
            shadows == 0.0 && midtones == 0.0 && highlights == 0.0
        };
        [
            (
                p.red_strength,
                p.red_shadows,
                p.red_midtones,
                p.red_highlights,
            ),
            (
                p.green_strength,
                p.green_shadows,
                p.green_midtones,
                p.green_highlights,
            ),
            (
                p.blue_strength,
                p.blue_shadows,
                p.blue_midtones,
                p.blue_highlights,
            ),
        ]
        .into_iter()
        .all(|(strength, shadows, midtones, highlights)| {
            strength == 0.0 || channel_balance_is_zero(shadows, midtones, highlights)
        })
    }

    /// Hashes all 31 canonical effective parameters and the compiled time state
    /// in a fixed order: the 30 canonical floats, `monochrome` byte, three tint
    /// floats, blend-mode byte, the quantized seed, `k`, `k+1` and `w`.
    ///
    /// The legacy `amount`/`size` are deliberately absent: editing them on a v2
    /// bag changes neither this hash nor any pixel. Every v2 control is hashed
    /// even when its mechanism is inactive (for example RGB strengths under
    /// monochrome), so changing any v2 parameter always produces a new key.
    ///
    /// A non-`none` Stage-D preset additionally writes a `0x01` marker, the
    /// preset byte and all five profile fields (intensity gain, three strength
    /// gains, size gain and pattern salt) so tuning the profile table also
    /// invalidates cached results. `none` writes nothing at all, keeping the
    /// Stage-C hash bytes and cache keys bit-identical.
    pub fn hash_controls(&self, state: &mut impl Hasher) {
        let p = &self.parameters;
        p.intensity.to_bits().hash(state);
        p.grain_size.to_bits().hash(state);
        p.softness.to_bits().hash(state);
        p.aspect_ratio.to_bits().hash(state);
        p.red_strength.to_bits().hash(state);
        p.green_strength.to_bits().hash(state);
        p.blue_strength.to_bits().hash(state);
        p.red_size.to_bits().hash(state);
        p.green_size.to_bits().hash(state);
        p.blue_size.to_bits().hash(state);
        u8::from(p.monochrome).hash(state);
        p.saturation.to_bits().hash(state);
        p.tint_amount.to_bits().hash(state);
        for component in p.tint_color {
            component.to_bits().hash(state);
        }
        p.blend_mode.as_u8().hash(state);
        p.shadows.to_bits().hash(state);
        p.midtones.to_bits().hash(state);
        p.highlights.to_bits().hash(state);
        p.midpoint.to_bits().hash(state);
        p.red_shadows.to_bits().hash(state);
        p.red_midtones.to_bits().hash(state);
        p.red_highlights.to_bits().hash(state);
        p.green_shadows.to_bits().hash(state);
        p.green_midtones.to_bits().hash(state);
        p.green_highlights.to_bits().hash(state);
        p.blue_shadows.to_bits().hash(state);
        p.blue_midtones.to_bits().hash(state);
        p.blue_highlights.to_bits().hash(state);
        p.animation_speed.to_bits().hash(state);
        p.animation_smoothly.to_bits().hash(state);
        self.seed.hash(state);
        self.sample_index.hash(state);
        self.next_sample_index.hash(state);
        self.blend_weight.to_bits().hash(state);
        if self.preset != FilmGrainPreset::None {
            0x01_u8.hash(state);
            self.preset.as_u8().hash(state);
            let profile = self.preset.profile();
            profile.intensity_gain.to_bits().hash(state);
            for gain in profile.strength_gain {
                gain.to_bits().hash(state);
            }
            profile.size_gain.to_bits().hash(state);
            profile.pattern_salt.hash(state);
        }
    }
}

impl Default for FilmGrainGrade {
    /// The fresh workbook defaults compiled at frame coordinate zero.
    fn default() -> Self {
        Self::new(FilmGrainParameters::default(), 0.0)
            .expect("the documented Film Grain defaults are in range")
    }
}

/// Definition-stable identity of one builtin Grain parameter.
fn grain_parameter_id(parameter: &str) -> mondrian_core::ParameterId {
    EffectType::Grain
        .parameter_id(parameter)
        .expect("builtin Grain parameter identity")
}

/// Whether the bag stores one definition-stable Grain parameter identity,
/// regardless of instance-scoped authoring paths (placed clips namespace paths).
fn has_grain_parameter(effect: &EffectNode, parameter: &str) -> bool {
    let expected = grain_parameter_id(parameter);
    effect
        .properties
        .iter()
        .any(|(_, property)| property.descriptor.parameter_id() == &expected)
}

/// Structural presentation predicate: true when a Grain bag stores at least
/// one of the 49 v2-exclusive keys (Stage A/B, Stage C or Stage D), even when
/// the rest of the bag is malformed. Legacy bags store none of them.
/// Definition-stable identity keeps the answer unchanged after clip placement
/// namespaces the authoring paths.
#[must_use]
pub fn grain_uses_film_grain_dialect(effect: &EffectNode) -> bool {
    if effect.effect_type != EffectType::Grain {
        return false;
    }
    FILM_GRAIN_V2_PARAMETER_IDS
        .iter()
        .chain(FILM_GRAIN_STAGE_C_PARAMETER_IDS.iter())
        .chain(FILM_GRAIN_STAGE_D_PARAMETER_IDS.iter())
        .any(|parameter| has_grain_parameter(effect, parameter))
}

/// Classifies a Grain bag and enforces the complete-bag rule.
///
/// The legacy dialect is any saved subset of `amount`/`size` with no v2 key
/// and no other key. A Stage-A/B-only v2 key selects the preserved complete
/// 33-property shape (both legacy rows plus all 31 Stage-A/B keys). Any Stage C
/// key (with no Stage D key) selects the preserved Stage-C shape, which must
/// carry exactly all 44 canonical descriptors (legacy + 31 Stage-A/B + 11
/// Stage C). Any Stage D key selects the fresh Stage-D shape, which must carry
/// exactly all 51 descriptors (legacy + 31 Stage-A/B + 11 Stage C + 7 Stage
/// D). Partial, mixed, duplicate and extra-key bags fail closed; nothing is
/// defaulted, inferred or silently migrated here.
///
/// # Errors
///
/// Returns [`FilmGrainError::WrongEffectType`] for another effect,
/// [`FilmGrainError::MissingParameter`] for an incomplete v2 bag and
/// [`FilmGrainError::MixedDialect`] for duplicate, extra or non-canonical keys.
pub fn film_grain_dialect(effect: &EffectNode) -> Result<FilmGrainDialect, FilmGrainError> {
    if effect.effect_type != EffectType::Grain {
        return Err(FilmGrainError::WrongEffectType);
    }
    let stored = effect
        .properties
        .iter()
        .map(|(_, property)| property.descriptor.parameter_id())
        .collect::<Vec<&mondrian_core::ParameterId>>();
    let mut unique = std::collections::HashSet::with_capacity(stored.len());
    for parameter_id in &stored {
        if !unique.insert(*parameter_id) {
            return Err(FilmGrainError::MixedDialect);
        }
    }
    let has = |parameter: &str| {
        let expected = grain_parameter_id(parameter);
        stored.contains(&&expected)
    };
    let has_stage_c = FILM_GRAIN_STAGE_C_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    let has_stage_d = FILM_GRAIN_STAGE_D_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    let has_stage_ab = FILM_GRAIN_V2_PARAMETER_IDS.iter().any(|parameter| has(parameter));
    if !has_stage_ab && !has_stage_c && !has_stage_d {
        let only_legacy = stored.iter().all(|parameter_id| {
            FILM_GRAIN_LEGACY_PARAMETER_IDS
                .iter()
                .any(|parameter| grain_parameter_id(parameter) == **parameter_id)
        });
        if !only_legacy {
            return Err(FilmGrainError::MixedDialect);
        }
        return Ok(FilmGrainDialect::Legacy);
    }
    let stage_c = has_stage_c || has_stage_d;
    let mut required = FILM_GRAIN_LEGACY_PARAMETER_IDS.to_vec();
    required.extend(FILM_GRAIN_V2_PARAMETER_IDS);
    if stage_c {
        required.extend(FILM_GRAIN_STAGE_C_PARAMETER_IDS);
    }
    if has_stage_d {
        required.extend(FILM_GRAIN_STAGE_D_PARAMETER_IDS);
    }
    for parameter in &required {
        if !has(parameter) {
            return Err(FilmGrainError::MissingParameter { parameter });
        }
    }
    if stored.len() != required.len() {
        return Err(FilmGrainError::MixedDialect);
    }
    Ok(if has_stage_d {
        FilmGrainDialect::StageD
    } else if stage_c {
        FilmGrainDialect::StageC
    } else {
        FilmGrainDialect::StageAb
    })
}

/// Evaluates a Grain node at `time`.
///
/// Returns `Ok(None)` for the frozen legacy dialect (the caller keeps the old
/// `amount` path, reading only `amount`). A Stage-A/B, Stage-C or Stage-D node
/// returns the validated canonical grade compiled for the resolved frame
/// coordinate; the legacy `amount` and `size` are never read in those
/// dialects. Every Stage-A/B property is evaluated at the exact authored time
/// and validated, so animated values are checked per frame. A Stage-C node
/// also validates the 11 matte/mask controls (their nodes are appended by the
/// builder, not folded into the grade); a Stage-D node additionally validates
/// the preset and the six viewer-preview controls in schema order. A
/// non-`none` preset is compiled into the grade without overwriting the 31
/// authored controls. Any failure is a typed error naming the parameter; the
/// caller must fail closed as `InvalidAuthorState` and never fall back to
/// legacy.
///
/// `frame_context` is the owning sequence's frame grid: the frame coordinate is
/// `frame_context.frame_coordinate(time)`, falling back to `time * 24` only
/// when no context was supplied (the same fallback as FilmLook). A non-finite
/// coordinate or compiled animation time is rejected, never used as a salt.
///
/// # Errors
///
/// Propagates the structural/dialect and per-parameter validation errors from
/// [`film_grain_dialect`], the value readers, [`FilmGrainGrade::new_with_preset`],
/// [`film_grain_stage_c_from_node`] and [`film_grain_stage_d_from_node`].
pub fn film_grain_grade_from_node(
    effect: &EffectNode,
    time: TimelineTime,
    frame_context: Option<EffectFrameContext>,
) -> Result<Option<FilmGrainGrade>, FilmGrainError> {
    let dialect = film_grain_dialect(effect)?;
    if dialect == FilmGrainDialect::Legacy {
        return Ok(None);
    }
    let value = |parameter: &'static str| -> Result<PropertyValue, FilmGrainError> {
        effect
            .evaluate_parameter(&grain_parameter_id(parameter), time)
            .ok_or(FilmGrainError::MissingParameter { parameter })
    };
    let number = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let boolean = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Bool(flag) => Ok(flag),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let tint_color = match value("tint_color")? {
        PropertyValue::Color(color) => validated_color_rgb("tint_color", color)?,
        _ => return Err(FilmGrainError::WrongType { parameter: "tint_color" }),
    };
    let blend_mode = match value("blend_mode")? {
        PropertyValue::Enum(key) => FilmGrainBlendMode::from_key(&key)
            .ok_or(FilmGrainError::UnknownOption { parameter: "blend_mode", key })?,
        _ => return Err(FilmGrainError::WrongType { parameter: "blend_mode" }),
    };
    let preset = if dialect == FilmGrainDialect::StageD {
        match value("preset")? {
            PropertyValue::Enum(key) => FilmGrainPreset::from_key(&key)
                .ok_or(FilmGrainError::UnknownOption { parameter: "preset", key })?,
            _ => return Err(FilmGrainError::WrongType { parameter: "preset" }),
        }
    } else {
        FilmGrainPreset::None
    };
    let parameters = FilmGrainParameters {
        intensity: number("intensity")?,
        grain_size: number("grain_size")?,
        softness: number("softness")?,
        aspect_ratio: number("aspect_ratio")?,
        red_strength: number("red_strength")?,
        green_strength: number("green_strength")?,
        blue_strength: number("blue_strength")?,
        red_size: number("red_size")?,
        green_size: number("green_size")?,
        blue_size: number("blue_size")?,
        monochrome: boolean("monochrome")?,
        saturation: number("saturation")?,
        tint_amount: number("tint_amount")?,
        tint_color,
        blend_mode,
        shadows: number("shadows")?,
        midtones: number("midtones")?,
        highlights: number("highlights")?,
        midpoint: number("midpoint")?,
        red_shadows: number("red_shadows")?,
        red_midtones: number("red_midtones")?,
        red_highlights: number("red_highlights")?,
        green_shadows: number("green_shadows")?,
        green_midtones: number("green_midtones")?,
        green_highlights: number("green_highlights")?,
        blue_shadows: number("blue_shadows")?,
        blue_midtones: number("blue_midtones")?,
        blue_highlights: number("blue_highlights")?,
        animation_speed: number("animation_speed")?,
        animation_smoothly: number("animation_smoothly")?,
        random_seed: number("random_seed")?,
    };
    let frame_coordinate = frame_context
        .map(|frames| frames.frame_coordinate(time))
        .unwrap_or_else(|| time.to_f64() * FILM_GRAIN_FALLBACK_FRAME_RATE);
    let grade = FilmGrainGrade::new_with_preset(parameters, preset, frame_coordinate)?;
    if matches!(dialect, FilmGrainDialect::StageC | FilmGrainDialect::StageD) {
        parse_stage_c(effect, time)?;
    }
    if dialect == FilmGrainDialect::StageD {
        parse_stage_d(effect, time)?;
    }
    Ok(Some(grade))
}

/// Validates and compiles the eleven Stage C matte/mask controls for `time`.
///
/// Returns `Ok(None)` for the frozen legacy dialect and the preserved
/// Stage-A/B dialect (which never reads a Stage C key). A Stage-C or Stage-D
/// node returns the canonical controls in schema order with the same
/// finiteness, hard-range and menu-key validation as the grade.
/// `matte_source` must be a valid static [`PropertyValue::VisualSource`] (bound
/// or explicitly `Unbound`); a wrong value type is
/// [`FilmGrainError::WrongType`] and an invalid stored source binding is
/// [`FilmGrainError::InvalidVisualSource`].
///
/// # Errors
///
/// Propagates structural errors from [`film_grain_dialect`] and parameter-named
/// value errors. Every Stage C control fails closed; nothing is defaulted,
/// clamped or migrated.
pub fn film_grain_stage_c_from_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<Option<FilmGrainStageC>, FilmGrainError> {
    if !matches!(
        film_grain_dialect(effect)?,
        FilmGrainDialect::StageC | FilmGrainDialect::StageD
    ) {
        return Ok(None);
    }
    parse_stage_c(effect, time).map(Some)
}

/// Validates and compiles the seven Stage D preset and viewer-preview controls
/// for `time`.
///
/// Returns `Ok(None)` for the frozen legacy dialect and the preserved
/// Stage-A/B and Stage-C dialects (which never read a Stage D key). A Stage-D
/// node returns the canonical controls in schema order: the `preset` and
/// `view` menu keys, a finite `preview_center` vector, `preview_width` and
/// `preview_height` in the inclusive `50..=1024` range, and the validated
/// RGBA `preview_border_color`. `border` is that colour when `preview_border`
/// is true and `[0.0; 4]` otherwise; all seven controls are still validated
/// when `preview_border` is false or `view = final`.
///
/// # Errors
///
/// Propagates structural errors from [`film_grain_dialect`] and parameter-named
/// value errors. Every Stage D control fails closed; nothing is defaulted,
/// clamped or migrated.
pub fn film_grain_stage_d_from_node(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<Option<FilmGrainStageD>, FilmGrainError> {
    if film_grain_dialect(effect)? != FilmGrainDialect::StageD {
        return Ok(None);
    }
    parse_stage_d(effect, time).map(Some)
}

/// Validates one stored RGBA color using the hard 0..1 contract and returns its
/// RGB channels. Every component (including the ignored alpha) must be finite
/// and within range.
fn validated_color_rgb(parameter: &'static str, color: Color) -> Result<[f32; 3], FilmGrainError> {
    let [r, g, b, _] = validated_color_rgba(parameter, color)?;
    Ok([r, g, b])
}

/// Validates one stored RGBA color using the hard 0..1 contract and returns all
/// four channels. Every component must be finite and within range.
fn validated_color_rgba(parameter: &'static str, color: Color) -> Result<[f32; 4], FilmGrainError> {
    if !color.r.is_finite() || !color.g.is_finite() || !color.b.is_finite() || !color.a.is_finite()
    {
        return Err(FilmGrainError::NonFinite { parameter });
    }
    if !(0.0..=1.0).contains(&color.r)
        || !(0.0..=1.0).contains(&color.g)
        || !(0.0..=1.0).contains(&color.b)
        || !(0.0..=1.0).contains(&color.a)
    {
        return Err(FilmGrainError::OutOfRange { parameter });
    }
    Ok([color.r, color.g, color.b, color.a])
}

/// Parses and validates the 11 Stage C controls of an already-classified
/// Stage-C bag, in schema order.
fn parse_stage_c(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<FilmGrainStageC, FilmGrainError> {
    let value = |parameter: &'static str| -> Result<PropertyValue, FilmGrainError> {
        effect
            .evaluate_parameter(&grain_parameter_id(parameter), time)
            .ok_or(FilmGrainError::MissingParameter { parameter })
    };
    let number = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let boolean = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Bool(flag) => Ok(flag),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let enum_key = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Enum(key) => Ok(key),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let blend_amount = validate_parameter(
        "blend_amount",
        number("blend_amount")?,
        0.0,
        FILM_GRAIN_MAX_BLEND_AMOUNT,
    )?;
    let matte_combination_key = enum_key("matte_combination")?;
    let matte_combination = FilmGrainMatteCombination::from_key(&matte_combination_key).ok_or(
        FilmGrainError::UnknownOption {
            parameter: "matte_combination",
            key: matte_combination_key,
        },
    )?;
    let matte_blur = validate_parameter(
        "matte_blur",
        number("matte_blur")?,
        0.0,
        FILM_GRAIN_MAX_MATTE_BLUR,
    )?;
    let match_mode_key = enum_key("match_mode")?;
    let match_mode = GrainColorMatchMode::from_key(&match_mode_key)
        .ok_or(FilmGrainError::UnknownOption { parameter: "match_mode", key: match_mode_key })?;
    let match_color = match value("match_color")? {
        PropertyValue::Color(color) => validated_color_rgb("match_color", color)?,
        _ => return Err(FilmGrainError::WrongType { parameter: "match_color" }),
    };
    let match_tolerance = validate_parameter(
        "match_tolerance",
        number("match_tolerance")?,
        0.0,
        FILM_GRAIN_MAX_MATCH_NORMALIZED,
    )?;
    let match_softness = validate_parameter(
        "match_softness",
        number("match_softness")?,
        0.0,
        FILM_GRAIN_MAX_MATCH_NORMALIZED,
    )?;
    let match_invert = boolean("match_invert")?;
    let matte_source = match value("matte_source")? {
        PropertyValue::VisualSource(reference) => {
            let parameter_id = grain_parameter_id("matte_source");
            if effect.evaluate_visual_source_parameter(&parameter_id) != Some(reference) {
                return Err(FilmGrainError::InvalidVisualSource { parameter: "matte_source" });
            }
            reference
        }
        _ => return Err(FilmGrainError::WrongType { parameter: "matte_source" }),
    };
    let matte_channel_key = enum_key("matte_channel")?;
    let matte_channel = FilmGrainMatteChannel::from_key(&matte_channel_key).ok_or(
        FilmGrainError::UnknownOption { parameter: "matte_channel", key: matte_channel_key },
    )?;
    let matte_size_key = enum_key("matte_size")?;
    let matte_size = FilmGrainMatteSize::from_key(&matte_size_key)
        .ok_or(FilmGrainError::UnknownOption { parameter: "matte_size", key: matte_size_key })?;
    Ok(FilmGrainStageC {
        blend_amount,
        matte_combination,
        matte_blur,
        match_mode,
        match_color,
        match_tolerance,
        match_softness,
        match_invert,
        matte_source,
        matte_channel,
        matte_size,
    })
}

/// Parses and validates the seven Stage D controls of an already-classified
/// Stage-D bag, in schema order.
fn parse_stage_d(
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<FilmGrainStageD, FilmGrainError> {
    let value = |parameter: &'static str| -> Result<PropertyValue, FilmGrainError> {
        effect
            .evaluate_parameter(&grain_parameter_id(parameter), time)
            .ok_or(FilmGrainError::MissingParameter { parameter })
    };
    let number = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Float(number) => Ok(number),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let boolean = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Bool(flag) => Ok(flag),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let enum_key = |parameter: &'static str| match value(parameter)? {
        PropertyValue::Enum(key) => Ok(key),
        _ => Err(FilmGrainError::WrongType { parameter }),
    };
    let preset_key = enum_key("preset")?;
    let preset = FilmGrainPreset::from_key(&preset_key)
        .ok_or(FilmGrainError::UnknownOption { parameter: "preset", key: preset_key })?;
    let view_key = enum_key("view")?;
    let view = FilmGrainView::from_key(&view_key)
        .ok_or(FilmGrainError::UnknownOption { parameter: "view", key: view_key })?;
    let center = match value("preview_center")? {
        PropertyValue::Vec2(center) => {
            let center = center.to_array();
            if !center.iter().all(|component| component.is_finite()) {
                return Err(FilmGrainError::NonFinite { parameter: "preview_center" });
            }
            center.map(canonical_zero)
        }
        _ => return Err(FilmGrainError::WrongType { parameter: "preview_center" }),
    };
    let width = validate_parameter(
        "preview_width",
        number("preview_width")?,
        FILM_GRAIN_MIN_PREVIEW_SIZE,
        FILM_GRAIN_MAX_PREVIEW_SIZE,
    )?;
    let height = validate_parameter(
        "preview_height",
        number("preview_height")?,
        FILM_GRAIN_MIN_PREVIEW_SIZE,
        FILM_GRAIN_MAX_PREVIEW_SIZE,
    )?;
    let preview_border = boolean("preview_border")?;
    let border_color = match value("preview_border_color")? {
        PropertyValue::Color(color) => validated_color_rgba("preview_border_color", color)?,
        _ => return Err(FilmGrainError::WrongType { parameter: "preview_border_color" }),
    };
    let border = if preview_border {
        border_color
    } else {
        [0.0; 4]
    };
    Ok(FilmGrainStageD { preset, view, center, width, height, border })
}

/// Keeps Film Grain v2 authoring errors parameter-named when the generic
/// property-schema gate rejects a tampered or reopened node first. Legacy bags
/// return `None` here and keep the generic legacy validation message.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    if effect.effect_type != EffectType::Grain {
        return None;
    }
    film_grain_grade_from_node(effect, TimelineTime::ZERO, None)
        .err()
        .map(|error| error.to_string())
}

/// Primitive temporal input extent declared for a Stage C or Stage D Grain
/// instance.
///
/// Only a Stage-C/Stage-D bag with a potentially positive mix and a bound,
/// retimed visual-source matte reads an auxiliary history sample. The finite
/// extent is the exact authored retime offset; every other Stage-C/Stage-D
/// (and every legacy or Stage-A/B) instance stays current-frame. The Stage D
/// `view = preview` node is a current-frame comparison and adds no temporal
/// read; the grain kernel never reads primary history.
pub(crate) fn author_time_extent(effect: &EffectNode) -> crate::EffectTemporalInputExtent {
    if !matches!(
        film_grain_dialect(effect),
        Ok(FilmGrainDialect::StageC | FilmGrainDialect::StageD)
    ) {
        return crate::EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let amount = grain_parameter_id("blend_amount");
    let may_mix = effect.properties.iter().any(|(_, property)| {
        property.descriptor.parameter_id() == &amount
            && (matches!(property.static_value(), PropertyValue::Float(value) if *value > 0.0)
                || (property.is_enabled() && property.is_animated()))
    });
    if !may_mix {
        return crate::EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let source = grain_parameter_id("matte_source");
    match effect
        .evaluate_visual_source_parameter(&source)
        .and_then(VisualSourceReference::retime)
    {
        Some(retime) => crate::graph::temporal_input_extent_for_sample_offset(retime.time_offset),
        None => crate::EffectTemporalInputExtent::CURRENT_FRAME,
    }
}

fn append_film_grain_color_matte(
    graph: &mut EffectGraphBuilderState,
    original: EffectGraphNodeId,
    qualifier: PreparedQualifier,
) -> EffectGraphNodeId {
    graph.set_current_output(original);
    graph.append_unary_in_domain(
        EffectRenderOp::Qualifier { qualifier: std::sync::Arc::new(qualifier) },
        EffectColorDomainContract {
            input: EffectColorDomain::SceneLinearRgb,
            output: EffectColorDomain::AlphaMask,
        },
    )
}

/// Appends the Stage C matte branch around an already-emitted `FilmGrain`
/// operation and returns the final AlphaMask node, or `None` when neither the
/// colour match nor the layer branch exists (the matte is all black).
///
/// On the `None` path the current output is restored to the graded image, so
/// the builder can skip `MatteMix` and leave the Stage-B graph untouched. The
/// colour branch reads the ungraded entering picture; the layer branch opens
/// the existing Float32 scene-linear straight auxiliary raster. Both feed the
/// existing Multiply/Screen combine, optional alpha-only feather and the
/// caller's MatteMix. No uniform full-matte fallback is ever synthesized.
pub(crate) fn append_film_grain_matte(
    effect: &EffectNode,
    context: EffectEvalContext,
    graph: &mut EffectGraphBuilderState,
    original: EffectGraphNodeId,
    matte: &FilmGrainStageC,
) -> Result<Option<EffectGraphNodeId>, EffectGraphBuildError> {
    let graded = graph.current_output();
    if matte.blend_amount <= 0.0 {
        graph.set_current_output(graded);
        return Ok(None);
    }
    let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason,
    };
    let color_mask = if matte.match_mode == GrainColorMatchMode::Off {
        None
    } else {
        let qualifier = PreparedQualifier::new_color_match(
            matte.match_mode,
            matte.match_color,
            matte.match_tolerance,
            matte.match_softness,
            matte.match_invert,
            context.working_color_space,
        )
        .map_err(|error| invalid(error.to_string()))?
        .ok_or_else(|| invalid("Film Grain colour match is enabled without a qualifier".into()))?;
        Some(append_film_grain_color_matte(graph, original, qualifier))
    };
    let layer_mask = match matte.matte_source {
        VisualSourceReference::Unbound => None,
        _ => {
            let source = grain_parameter_id("matte_source");
            let (channel, invert) = matte.matte_channel.set_matte_channel();
            let auxiliary = graph.append_visual_source_input(
                effect,
                &source,
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                EffectColorDomainContract::SCENE_LINEAR,
            )?;
            Some(graph.add_layer_matte(
                original,
                auxiliary,
                channel,
                invert,
                matte.matte_size == FilmGrainMatteSize::Stretch,
            ))
        }
    };
    let matte_node = match (color_mask, layer_mask) {
        (Some(color), Some(layer)) => {
            let combination = match matte.matte_combination {
                FilmGrainMatteCombination::Multiply => MaskCombineMode::Multiply,
                FilmGrainMatteCombination::Screen => MaskCombineMode::Screen,
            };
            graph.add_mask_combine_with_mode(color, layer, combination)
        }
        (Some(mask), None) | (None, Some(mask)) => mask,
        (None, None) => {
            // Neither branch exists: the matte is all black. Keep the graded
            // image as current output and never synthesize Denoise's full matte.
            graph.set_current_output(graded);
            return Ok(None);
        }
    };
    graph.set_current_output(matte_node);
    let feathered = graph
        .append_matte_feather(matte.matte_blur)
        .map_err(|_| invalid("Film Grain matte_blur could not be applied".into()))?;
    Ok(Some(feathered))
}

/// Per-channel lattice scales and effective salts for one compiled grade:
/// `(sx, sy)` for each coloured field, or the shared luma field when monochrome
/// (all three scale entries are identical). `salt` already includes the preset
/// `pattern_salt`; for `none` it is exactly the base R/G/B or luminance salt.
struct FilmGrainLattice {
    scale_x: [f32; 3],
    scale_y: [f32; 3],
    salt: [u32; 3],
    monochrome: bool,
}

impl FilmGrainLattice {
    /// `base = (1 + grain_size) * size_gain`; `a = 0.25 + 0.75 * aspect_ratio`;
    /// `f_c = monochrome ? 1 : 0.5 + 0.5 * ch_size[c]`;
    /// `sx_c = base * a * f_c`; `sy_c = base * f_c / a`;
    /// `salt_eff[c] = base_salt[c].wrapping_add(pattern_salt)`.
    /// `none` takes the exact neutral fast path: `size_gain == 1` is not
    /// multiplied and `pattern_salt == 0` is not added.
    fn for_grade(grade: &FilmGrainGrade) -> Self {
        let p = &grade.parameters;
        let preset = grade.preset;
        let profile = preset.profile();
        let base = if preset == FilmGrainPreset::None {
            1.0 + p.grain_size
        } else {
            (1.0 + p.grain_size) * profile.size_gain
        };
        let aspect = 0.25 + 0.75 * p.aspect_ratio;
        let channel_sizes = if p.monochrome {
            [1.0_f32; 3]
        } else {
            [
                0.5 + 0.5 * p.red_size,
                0.5 + 0.5 * p.green_size,
                0.5 + 0.5 * p.blue_size,
            ]
        };
        let mut scale_x = [0.0_f32; 3];
        let mut scale_y = [0.0_f32; 3];
        for channel in 0..3 {
            let factor = channel_sizes[channel];
            scale_x[channel] = base * aspect * factor;
            scale_y[channel] = base * factor / aspect;
        }
        let base_salts = if p.monochrome {
            [NOISE_SALT_LUMINANCE; 3]
        } else {
            [NOISE_SALT_RED, NOISE_SALT_GREEN, NOISE_SALT_BLUE]
        };
        let salt = if preset == FilmGrainPreset::None {
            base_salts
        } else {
            base_salts.map(|salt| salt.wrapping_add(profile.pattern_salt))
        };
        Self { scale_x, scale_y, salt, monochrome: p.monochrome }
    }
}

/// Interpolation phase `phi(t)`; `s = softness / 10` ranges from linear (`0`)
/// to quintic smootherstep (`10`), always keeping one lattice cell of support.
fn lattice_phase(t: f32, softness: f32) -> f32 {
    let s = softness / 10.0;
    let quintic = t * t * t * (t * (6.0 * t - 15.0) + 10.0);
    (1.0 - s) * t + s * quintic
}

/// Bilinear hash-lattice sample with `phi` interpolation at a frame-absolute
/// pixel centre `(x, y)`. `salt` already includes seed and sample index.
fn lattice_sample(scale_x: f32, scale_y: f32, softness: f32, salt: u32, x: f32, y: f32) -> f32 {
    let qx = x / scale_x;
    let qy = y / scale_y;
    let ix_floor = qx.floor();
    let iy_floor = qy.floor();
    let fx = lattice_phase(qx - ix_floor, softness);
    let fy = lattice_phase(qy - iy_floor, softness);
    // Frame-absolute pixel centres are positive, so the lattice index is
    // non-negative; the two's-complement i64->u32 cast keeps negative sample
    // indices (negative frame coordinates) deterministic as well.
    let ix = (ix_floor as i64) as u32;
    let iy = (iy_floor as i64) as u32;
    let ix_next = ix.wrapping_add(1);
    let iy_next = iy.wrapping_add(1);
    let v00 = noise_sample(ix, iy, salt);
    let v10 = noise_sample(ix_next, iy, salt);
    let v01 = noise_sample(ix, iy_next, salt);
    let v11 = noise_sample(ix_next, iy_next, salt);
    let top = v00 + (v10 - v00) * fx;
    let bottom = v01 + (v11 - v01) * fx;
    top + (bottom - top) * fy
}

/// One field value at one lattice sample index `k`, using the existing
/// two's-complement-safe noise hash with the field's salt.
fn field_sample(
    grade: &FilmGrainGrade,
    scale_x: f32,
    scale_y: f32,
    salt: u32,
    k: i64,
    x: f32,
    y: f32,
) -> f32 {
    let salt = noise_hash(grade.seed, k as u32, salt);
    lattice_sample(scale_x, scale_y, grade.parameters.softness, salt, x, y)
}

/// Deterministic animation: fade between the compiled samples `k` and `k + 1`
/// with RMS-normalised weight, exactly `n(k)` when `w == 0`.
fn animated_field(
    grade: &FilmGrainGrade,
    scale_x: f32,
    scale_y: f32,
    salt: u32,
    x: f32,
    y: f32,
) -> f32 {
    let current = field_sample(grade, scale_x, scale_y, salt, grade.sample_index, x, y);
    let w = grade.blend_weight;
    if w == 0.0 {
        return current;
    }
    let next = field_sample(grade, scale_x, scale_y, salt, grade.next_sample_index, x, y);
    let inverse = 1.0 - w;
    // RMS normalisation keeps the perturbation energy constant through a fade.
    let norm = (inverse * inverse + w * w).sqrt();
    (inverse * current + w * next) / norm
}

/// The three channel field values `n_r, n_g, n_b` at one pixel. Monochrome
/// evaluates the single luma lattice once and repeats the value.
fn channel_fields(grade: &FilmGrainGrade, lattice: &FilmGrainLattice, x: f32, y: f32) -> [f32; 3] {
    if lattice.monochrome {
        let n = animated_field(
            grade,
            lattice.scale_x[0],
            lattice.scale_y[0],
            lattice.salt[0],
            x,
            y,
        );
        [n, n, n]
    } else {
        [
            animated_field(
                grade,
                lattice.scale_x[0],
                lattice.scale_y[0],
                lattice.salt[0],
                x,
                y,
            ),
            animated_field(
                grade,
                lattice.scale_x[1],
                lattice.scale_y[1],
                lattice.salt[1],
                x,
                y,
            ),
            animated_field(
                grade,
                lattice.scale_x[2],
                lattice.scale_y[2],
                lattice.salt[2],
                x,
                y,
            ),
        ]
    }
}

/// Triangular tone basis `[B_S, B_M, B_H]` on the clamped source luma: a
/// partition of unity whose default unit weights give `W = 1`.
fn tone_bases(midpoint: f32, luma: f32) -> [f32; 3] {
    let shadows_basis = if midpoint > 0.0 {
        (1.0 - luma / midpoint).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let highlights_basis = if midpoint < 1.0 {
        ((luma - midpoint) / (1.0 - midpoint)).clamp(0.0, 1.0)
    } else if luma >= 1.0 {
        1.0
    } else {
        0.0
    };
    let midtones_basis = (1.0 - shadows_basis - highlights_basis).max(0.0);
    [shadows_basis, midtones_basis, highlights_basis]
}

/// Shared tone weight `W = shadows*B_S + midtones*B_M + highlights*B_H`.
fn tone_weight(parameters: &FilmGrainParameters, luma: f32) -> f32 {
    let [shadows_basis, midtones_basis, highlights_basis] = tone_bases(parameters.midpoint, luma);
    parameters.shadows * shadows_basis
        + parameters.midtones * midtones_basis
        + parameters.highlights * highlights_basis
}

/// Per-channel tone weights `W_c` for one clamped source luma (Stage B).
///
/// For each coloured channel, the RGB tonal-balance basis sum
/// `s_c*B_S + m_c*B_M + h_c*B_H` multiplies the shared tone weight `W`, so
/// `W_c = W * balance_sum_c`. Because the basis is a partition of unity, the
/// default unit balance weights have `balance_sum = 1` and leave every Stage-A
/// pixel bit-identical; in that case the shared weight is substituted directly
/// (no `1 * sum` round trip). `monochrome` ignores the RGB balance block and
/// returns `[W; 3]`, exactly as it ignores RGB strengths, RGB sizes and
/// saturation.
fn channel_tone_weights(parameters: &FilmGrainParameters, luma: f32) -> [f32; 3] {
    let weight = tone_weight(parameters, luma);
    if parameters.monochrome {
        return [weight; 3];
    }
    let bases = tone_bases(parameters.midpoint, luma);
    let balances = [
        [
            parameters.red_shadows,
            parameters.red_midtones,
            parameters.red_highlights,
        ],
        [
            parameters.green_shadows,
            parameters.green_midtones,
            parameters.green_highlights,
        ],
        [
            parameters.blue_shadows,
            parameters.blue_midtones,
            parameters.blue_highlights,
        ],
    ];
    let mut weights = [weight; 3];
    for (channel, [shadows, midtones, highlights]) in balances.into_iter().enumerate() {
        // The default unit weights sum to the partition of unity exactly; keep
        // Stage-A arithmetic bit-identical by returning the shared W directly.
        if shadows == 1.0 && midtones == 1.0 && highlights == 1.0 {
            continue;
        }
        let balance_sum = shadows * bases[0] + midtones * bases[1] + highlights * bases[2];
        weights[channel] = weight * balance_sum;
    }
    weights
}

/// Applies one Stage-A/B pixel exactly as the disclosed formulas specify,
/// scaled by the Stage D clean-room stock profile when a preset is active.
///
/// Pixels with any non-finite RGB/A component or non-positive alpha are
/// returned bit-untouched. Otherwise the straight RGB values are perturbed
/// without output clamping and alpha is preserved bit-for-bit.
fn apply_grain_pixel(
    grade: &FilmGrainGrade,
    lattice: &FilmGrainLattice,
    pixel: [f32; 4],
    x: f32,
    y: f32,
) -> [f32; 4] {
    if !pixel[0].is_finite()
        || !pixel[1].is_finite()
        || !pixel[2].is_finite()
        || !pixel[3].is_finite()
        || pixel[3] <= 0.0
    {
        return pixel;
    }
    let parameters = &grade.parameters;
    let fields = channel_fields(grade, lattice, x, y);
    // In monochrome all three fields equal the single luma lattice value, so
    // the weighted luma is exactly that value (no 1-ulp weight round-trip);
    // saturation then sees `n_c - L == 0` and is ignored exactly as specified.
    let field_luma = if parameters.monochrome {
        fields[0]
    } else {
        0.2126 * fields[0] + 0.7152 * fields[1] + 0.0722 * fields[2]
    };
    // Tone weighting uses only the clamped source luma; output is never clamped.
    let source_luma = (0.2126 * pixel[0] + 0.7152 * pixel[1] + 0.0722 * pixel[2]).clamp(0.0, 1.0);
    let weights = channel_tone_weights(parameters, source_luma);
    let tint_mean =
        (parameters.tint_color[0] + parameters.tint_color[1] + parameters.tint_color[2]) / 3.0;
    let tint_amount = parameters.tint_amount / 100.0;
    let strengths = [
        parameters.red_strength,
        parameters.green_strength,
        parameters.blue_strength,
    ];
    let preset = grade.preset;
    let profile = preset.profile();
    // Neutral fast path: `none` does not multiply by 1.0, so every Stage-C
    // operation and its rounding order is reproduced bit-for-bit.
    let intensity = if preset == FilmGrainPreset::None {
        parameters.intensity
    } else {
        parameters.intensity * profile.intensity_gain
    };
    let mut output = [0.0_f32; 3];
    for channel in 0..3 {
        let n = fields[channel];
        // Algebraically `L + saturation * (n_c - L)`. The two endpoint
        // saturation values are returned exactly so saturation 0 is a true
        // achromatic field (identical across channels) and saturation 1 returns
        // the sampled field (no 1-ulp cross-talk between channel sizes at the
        // neutral default). Intermediate values use the rearranged form
        // `n_c + (1 - saturation) * (L - n_c)`.
        let chroma = if parameters.saturation == 0.0 {
            field_luma
        } else if parameters.saturation == 1.0 {
            n
        } else {
            n + (1.0 - parameters.saturation) * (field_luma - n)
        };
        let tint = 3.0 * (parameters.tint_color[channel] - tint_mean);
        let g = chroma + tint_amount * tint * field_luma;
        let gain = if parameters.monochrome {
            1.0
        } else if preset == FilmGrainPreset::None {
            strengths[channel]
        } else {
            strengths[channel] * profile.strength_gain[channel]
        };
        let delta = FILM_GRAIN_DEPTH * intensity * gain * weights[channel] * g;
        let source = pixel[channel];
        // Blend weights use the clamped source component only.
        let s = source.clamp(0.0, 1.0);
        output[channel] = match parameters.blend_mode {
            FilmGrainBlendMode::Film => source + (1.0 - s) * (1.0 - s) * delta,
            FilmGrainBlendMode::Multiply => source * (1.0 + delta),
            FilmGrainBlendMode::Add => source + delta,
            FilmGrainBlendMode::Screen => source + (1.0 - s) * delta,
            FilmGrainBlendMode::Overlay => source + 4.0 * s * (1.0 - s) * delta,
        };
    }
    [output[0], output[1], output[2], pixel[3]]
}

/// Applies one compiled grade in place to a full-frame CPU Float32 buffer.
///
/// Coordinates are frame-absolute pixel centres (`col + 0.5`, `row + 0.5`,
/// origin upper-left). No scratch frames, temporal inputs or history are used.
/// An identity grade returns without touching the buffer. Alpha is preserved
/// exactly; pixels with non-positive alpha or any non-finite RGB/A are left
/// bit-untouched. Output is not clamped to `[0, 1]`.
///
/// # Errors
///
/// Returns [`FilmGrainError::FrameDimensions`] when the dimensions are zero,
/// overflow or do not match the pixel buffer.
pub fn film_grain_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &FilmGrainGrade,
) -> Result<(), FilmGrainError> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Err(FilmGrainError::FrameDimensions);
    }
    if grade.is_identity() {
        return Ok(());
    }
    let lattice = FilmGrainLattice::for_grade(grade);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = (index % width) as f32 + 0.5;
        let y = (index / width) as f32 + 0.5;
        *pixel = apply_grain_pixel(grade, &lattice, *pixel, x, y);
    }
    Ok(())
}

/// Applies the v2 lattice grain in place to one PixelLocal region of the frame
/// with cooperative cancellation.
///
/// The region is positioned in the complete frame: pixel `(local_x, local_y)`
/// uses the frame-absolute centre `(region.x + local_x + 0.5, region.y +
/// local_y + 0.5)`, so a partial region is bit-identical to the same pixels of
/// a full-frame apply. No scratch plane is allocated. Checkpoints fire before
/// work, at every 4096-pixel chunk and once after the final chunk; a checkpoint
/// error is propagated immediately and the caller owns the partially mutated
/// private buffer. Returns `Ok(false)` for empty or mismatched buffers without
/// touching them.
///
/// # Errors
///
/// Propagates the first error returned by `checkpoint`.
pub(crate) fn apply_film_grain_f32_region_controlled<E>(
    working: &mut [[f32; 4]],
    region: crate::adjustment::EffectRasterRegion,
    grade: FilmGrainGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    if region.width() == 0 || region.height() == 0 || !region.is_valid_for(working.len()) {
        return Ok(false);
    }
    if grade.is_identity() {
        return Ok(true);
    }
    let lattice = FilmGrainLattice::for_grade(&grade);
    let width = region.width() as usize;
    let x_origin = region.x() as f32;
    let y_origin = region.y() as f32;
    for (chunk_index, chunk) in working.chunks_mut(4_096).enumerate() {
        checkpoint()?;
        let start = chunk_index * 4_096;
        for (offset, pixel) in chunk.iter_mut().enumerate() {
            let index = start + offset;
            let local_x = index % width;
            let local_y = index / width;
            let x = x_origin + local_x as f32 + 0.5;
            let y = y_origin + local_y as f32 + 0.5;
            *pixel = apply_grain_pixel(&grade, &lattice, *pixel, x, y);
        }
    }
    checkpoint()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compiled(parameters: FilmGrainParameters, frame: f64) -> FilmGrainGrade {
        FilmGrainGrade::new(parameters, frame).expect("valid Film Grain grade")
    }

    fn close(actual: f32, expected: f32, tolerance: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: expected {expected}, got {actual}"
        );
    }

    fn grey_frame(width: usize, height: usize, value: f32, alpha: f32) -> Vec<[f32; 4]> {
        vec![[value, value, value, alpha]; width * height]
    }

    fn check_numeric_range(
        parameter: &'static str,
        minimum: f32,
        maximum: f32,
        set: impl Fn(&mut FilmGrainParameters, f32),
    ) {
        let mut at_min = FilmGrainParameters::default();
        set(&mut at_min, minimum);
        assert!(
            FilmGrainGrade::new(at_min, 0.0).is_ok(),
            "{parameter} accepts its minimum {minimum}"
        );
        let mut at_max = FilmGrainParameters::default();
        set(&mut at_max, maximum);
        assert!(
            FilmGrainGrade::new(at_max, 0.0).is_ok(),
            "{parameter} accepts its maximum {maximum}"
        );
        for bad in [minimum - 0.01, maximum + 0.01] {
            let mut parameters = FilmGrainParameters::default();
            set(&mut parameters, bad);
            match FilmGrainGrade::new(parameters, 0.0) {
                Err(FilmGrainError::OutOfRange { parameter: got }) => {
                    assert_eq!(got, parameter, "{parameter}={bad}");
                }
                other => panic!("{parameter}={bad}: expected OutOfRange, got {other:?}"),
            }
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut parameters = FilmGrainParameters::default();
            set(&mut parameters, bad);
            match FilmGrainGrade::new(parameters, 0.0) {
                Err(FilmGrainError::NonFinite { parameter: got }) => {
                    assert_eq!(got, parameter, "{parameter}={bad}");
                }
                other => panic!("{parameter}={bad}: expected NonFinite, got {other:?}"),
            }
        }
    }

    #[test]
    fn documented_defaults_and_hard_ranges_match_the_workbook_contract() {
        let parameters = FilmGrainParameters::default();
        assert_eq!(parameters.intensity, 1.0);
        assert_eq!(parameters.grain_size, 1.0);
        assert_eq!(parameters.softness, 1.0);
        assert_eq!(parameters.aspect_ratio, 1.0);
        assert_eq!(parameters.red_strength, 1.0);
        assert_eq!(parameters.green_strength, 1.0);
        assert_eq!(parameters.blue_strength, 1.0);
        assert_eq!(parameters.red_size, 1.0);
        assert_eq!(parameters.green_size, 1.0);
        assert_eq!(parameters.blue_size, 1.0);
        assert!(!parameters.monochrome);
        assert_eq!(parameters.saturation, 1.0);
        assert_eq!(parameters.tint_amount, 100.0);
        assert_eq!(parameters.tint_color, [1.0, 1.0, 1.0]);
        assert_eq!(parameters.blend_mode, FilmGrainBlendMode::Film);
        assert_eq!(parameters.shadows, 1.0);
        assert_eq!(parameters.midtones, 1.0);
        assert_eq!(parameters.highlights, 1.0);
        assert_eq!(parameters.midpoint, 0.5);
        assert_eq!(parameters.red_shadows, 1.0);
        assert_eq!(parameters.red_midtones, 1.0);
        assert_eq!(parameters.red_highlights, 1.0);
        assert_eq!(parameters.green_shadows, 1.0);
        assert_eq!(parameters.green_midtones, 1.0);
        assert_eq!(parameters.green_highlights, 1.0);
        assert_eq!(parameters.blue_shadows, 1.0);
        assert_eq!(parameters.blue_midtones, 1.0);
        assert_eq!(parameters.blue_highlights, 1.0);
        assert_eq!(parameters.animation_speed, 1.0);
        assert_eq!(parameters.animation_smoothly, 0.0);
        assert_eq!(parameters.random_seed, 0.0);

        check_numeric_range("intensity", 0.0, 100.0, |p, v| p.intensity = v);
        check_numeric_range("grain_size", 0.0, 10.0, |p, v| p.grain_size = v);
        check_numeric_range("softness", 0.0, 10.0, |p, v| p.softness = v);
        check_numeric_range("aspect_ratio", 0.0, 10.0, |p, v| p.aspect_ratio = v);
        check_numeric_range("red_strength", 0.0, 10.0, |p, v| p.red_strength = v);
        check_numeric_range("green_strength", 0.0, 10.0, |p, v| p.green_strength = v);
        check_numeric_range("blue_strength", 0.0, 10.0, |p, v| p.blue_strength = v);
        check_numeric_range("red_size", 0.0, 5.0, |p, v| p.red_size = v);
        check_numeric_range("green_size", 0.0, 5.0, |p, v| p.green_size = v);
        check_numeric_range("blue_size", 0.0, 5.0, |p, v| p.blue_size = v);
        check_numeric_range("saturation", 0.0, 2.0, |p, v| p.saturation = v);
        check_numeric_range("tint_amount", 0.0, 100.0, |p, v| p.tint_amount = v);
        check_numeric_range("tint_color", 0.0, 1.0, |p, v| p.tint_color[0] = v);
        check_numeric_range("tint_color", 0.0, 1.0, |p, v| p.tint_color[1] = v);
        check_numeric_range("tint_color", 0.0, 1.0, |p, v| p.tint_color[2] = v);
        check_numeric_range("shadows", 0.0, 5.0, |p, v| p.shadows = v);
        check_numeric_range("midtones", 0.0, 5.0, |p, v| p.midtones = v);
        check_numeric_range("highlights", 0.0, 5.0, |p, v| p.highlights = v);
        check_numeric_range("midpoint", 0.0, 1.0, |p, v| p.midpoint = v);
        check_numeric_range("red_shadows", 0.0, 5.0, |p, v| p.red_shadows = v);
        check_numeric_range("red_midtones", 0.0, 5.0, |p, v| p.red_midtones = v);
        check_numeric_range("red_highlights", 0.0, 5.0, |p, v| p.red_highlights = v);
        check_numeric_range("green_shadows", 0.0, 5.0, |p, v| p.green_shadows = v);
        check_numeric_range("green_midtones", 0.0, 5.0, |p, v| p.green_midtones = v);
        check_numeric_range("green_highlights", 0.0, 5.0, |p, v| p.green_highlights = v);
        check_numeric_range("blue_shadows", 0.0, 5.0, |p, v| p.blue_shadows = v);
        check_numeric_range("blue_midtones", 0.0, 5.0, |p, v| p.blue_midtones = v);
        check_numeric_range("blue_highlights", 0.0, 5.0, |p, v| p.blue_highlights = v);
        check_numeric_range("animation_speed", 0.0, 1.0, |p, v| p.animation_speed = v);
        check_numeric_range("animation_smoothly", 0.0, 1.0, |p, v| {
            p.animation_smoothly = v;
        });
        check_numeric_range("random_seed", 0.0, 10000.0, |p, v| p.random_seed = v);

        // The fresh default is explicitly non-identity and every blend key
        // round-trips with its documented order.
        assert!(!compiled(parameters, 0.0).is_identity());
        assert_eq!(
            FilmGrainBlendMode::ALL.map(FilmGrainBlendMode::as_key),
            ["film", "multiply", "add", "screen", "overlay"]
        );
        assert_eq!(
            FilmGrainBlendMode::ALL.map(FilmGrainBlendMode::as_u8),
            [0, 1, 2, 3, 4]
        );
        for mode in FilmGrainBlendMode::ALL {
            assert_eq!(FilmGrainBlendMode::from_key(mode.as_key()), Some(mode));
        }
        assert_eq!(FilmGrainBlendMode::from_key("difference"), None);
    }

    #[test]
    fn seed_quantization_negative_zero_and_frame_coordinate_finiteness() {
        for (authored, canonical, seed) in [
            (0.0_f32, 0.0_f32, 0u32),
            (-0.0, 0.0, 0),
            (0.49, 0.0, 0),
            (0.5, 1.0, 1),
            (1.4, 1.0, 1),
            (1.6, 2.0, 2),
            (9999.6, 10000.0, 10000),
            (10000.0, 10000.0, 10000),
        ] {
            let grade = compiled(
                FilmGrainParameters { random_seed: authored, ..Default::default() },
                0.0,
            );
            assert_eq!(grade.seed(), seed, "seed for {authored}");
            assert_eq!(grade.parameters().random_seed, canonical);
            assert_eq!(
                grade.parameters().random_seed.to_bits(),
                canonical.to_bits()
            );
        }
        // Two authored values that quantize to the same integer are the same
        // grade, hash and pixels; non-integer values never leak into the salt.
        let low = compiled(
            FilmGrainParameters { random_seed: 1.2, ..Default::default() },
            0.0,
        );
        let high = compiled(
            FilmGrainParameters { random_seed: 1.45, ..Default::default() },
            0.0,
        );
        assert_eq!(low, high);

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                FilmGrainGrade::new(FilmGrainParameters::default(), bad),
                Err(FilmGrainError::NonFiniteFrameCoordinate),
                "frame coordinate {bad}"
            );
        }
        // Negative zero coordinates canonicalize to the same grade as +0.
        assert_eq!(
            compiled(FilmGrainParameters::default(), -0.0),
            compiled(FilmGrainParameters::default(), 0.0)
        );
    }

    #[test]
    fn animation_compiles_speed_smoothness_and_negative_coordinates() {
        let at = |speed: f32, smoothly: f32, frame: f64| {
            compiled(
                FilmGrainParameters {
                    animation_speed: speed,
                    animation_smoothly: smoothly,
                    ..Default::default()
                },
                frame,
            )
        };
        // Some deliberate >1 frame coordinates are fine; speed is clamped at 1.
        let defaults = at(0.0, 0.0, 2.25);
        assert_eq!(
            (
                defaults.sample_index(),
                defaults.next_sample_index(),
                defaults.blend_weight()
            ),
            (0, 1, 0.0)
        );
        let speed_one = at(1.0, 0.0, 2.25);
        assert_eq!(
            (
                speed_one.sample_index(),
                speed_one.next_sample_index(),
                speed_one.blend_weight()
            ),
            (2, 3, 0.0)
        );
        let half = at(0.5, 0.5, 1.0);
        assert_eq!(
            (
                half.sample_index(),
                half.next_sample_index(),
                half.blend_weight()
            ),
            (0, 1, 0.25)
        );
        let half_smooth = at(0.5, 1.0, 3.0);
        assert_eq!(
            (
                half_smooth.sample_index(),
                half_smooth.next_sample_index(),
                half_smooth.blend_weight()
            ),
            (1, 2, 0.5)
        );
        // Negative frames use floor semantics and two's-complement indices.
        let negative = at(1.0, 1.0, -0.25);
        assert_eq!(
            (
                negative.sample_index(),
                negative.next_sample_index(),
                negative.blend_weight()
            ),
            (-1, 0, 0.75)
        );
        let negative_integer = at(1.0, 1.0, -1.0);
        assert_eq!(
            (
                negative_integer.sample_index(),
                negative_integer.next_sample_index(),
                negative_integer.blend_weight()
            ),
            (-1, 0, 0.0)
        );
        // Extreme finite coordinates saturate the index and stay deterministic.
        let saturated = at(1.0, 1.0, f64::MAX);
        assert_eq!(saturated.sample_index(), i64::MAX);
        assert_eq!(saturated.next_sample_index(), i64::MIN);
        assert_eq!(saturated.blend_weight(), 0.0);
        assert!(at(1.0, 1.0, 1.0e18).sample_index() > 0);
        // Sub-frame negative coordinate is handled, not rejected.
        assert!(at(1.0, 0.0, -0.5).sample_index() == -1);
    }

    #[test]
    fn identity_rules_match_the_disclosed_predicate() {
        assert!(!compiled(FilmGrainParameters::default(), 0.0).is_identity());
        assert!(compiled(
            FilmGrainParameters { intensity: 0.0, ..Default::default() },
            0.0
        )
        .is_identity());
        assert!(!compiled(
            FilmGrainParameters { intensity: 0.001, ..Default::default() },
            0.0
        )
        .is_identity());
        assert!(compiled(
            FilmGrainParameters {
                red_strength: 0.0,
                green_strength: 0.0,
                blue_strength: 0.0,
                ..Default::default()
            },
            0.0
        )
        .is_identity());
        // Monochrome ignores the RGB strengths and uses gain 1, so zero
        // strengths are still active there.
        assert!(!compiled(
            FilmGrainParameters {
                monochrome: true,
                red_strength: 0.0,
                green_strength: 0.0,
                blue_strength: 0.0,
                ..Default::default()
            },
            0.0
        )
        .is_identity());
        assert!(compiled(
            FilmGrainParameters {
                shadows: 0.0,
                midtones: 0.0,
                highlights: 0.0,
                ..Default::default()
            },
            0.0
        )
        .is_identity());
        // Stage B: with all nine RGB balance weights zero every coloured
        // channel's tone weight is zero, so a non-monochrome grade is identity;
        // one nonzero balance, one active channel, or monochrome breaks that.
        let zero_balances = FilmGrainParameters {
            red_shadows: 0.0,
            red_midtones: 0.0,
            red_highlights: 0.0,
            green_shadows: 0.0,
            green_midtones: 0.0,
            green_highlights: 0.0,
            blue_shadows: 0.0,
            blue_midtones: 0.0,
            blue_highlights: 0.0,
            ..Default::default()
        };
        assert!(compiled(zero_balances, 0.0).is_identity());
        assert!(!compiled(
            FilmGrainParameters { blue_highlights: 0.01, ..zero_balances },
            0.0
        )
        .is_identity());
        // Monochrome ignores RGB balances, so zero balances stay active there.
        assert!(!compiled(
            FilmGrainParameters { monochrome: true, ..zero_balances },
            0.0
        )
        .is_identity());
        // A zero-strength channel is inert even when its balance block is
        // nonzero; if every coloured channel is inert the grade is identity.
        let all_channels_inert = FilmGrainParameters {
            red_strength: 0.0,
            green_shadows: 0.0,
            green_midtones: 0.0,
            green_highlights: 0.0,
            blue_shadows: 0.0,
            blue_midtones: 0.0,
            blue_highlights: 0.0,
            ..Default::default()
        };
        assert!(compiled(all_channels_inert, 0.0).is_identity());
        // Red has a nonzero strength and unit balances, so it stays active.
        assert!(!compiled(
            FilmGrainParameters { red_strength: 1.0, ..all_channels_inert },
            0.0
        )
        .is_identity());
        // Merely freezing the animation or removing tint/chroma is not identity.
        for parameters in [
            FilmGrainParameters { animation_speed: 0.0, ..Default::default() },
            FilmGrainParameters { tint_amount: 0.0, ..Default::default() },
            FilmGrainParameters { saturation: 0.0, ..Default::default() },
            FilmGrainParameters { grain_size: 0.0, ..Default::default() },
        ] {
            assert!(!compiled(parameters, 0.0).is_identity(), "{parameters:?}");
        }
    }

    #[test]
    fn tone_weight_is_a_partition_of_unity_with_documented_endpoints() {
        let default = FilmGrainParameters::default();
        for luma in [0.0_f32, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            close(
                tone_weight(&default, luma),
                1.0,
                2.0e-6,
                "default unit tone weight",
            );
        }
        let weighted = FilmGrainParameters {
            shadows: 2.0,
            midtones: 3.0,
            highlights: 4.0,
            ..Default::default()
        };
        for (luma, expected) in [(0.0, 2.0), (0.25, 2.5), (0.5, 3.0), (0.75, 3.5), (1.0, 4.0)] {
            close(
                tone_weight(&weighted, luma),
                expected,
                3.0e-6,
                "midpoint .5 basis",
            );
        }
        // Midpoint exactly zero puts everything above luma 0 in the high branch.
        let at_zero = FilmGrainParameters { midpoint: 0.0, ..weighted };
        close(tone_weight(&at_zero, 0.0), 3.0, 2.0e-6, "p=0 at black");
        close(
            tone_weight(&at_zero, 0.25),
            3.0 * 0.75 + 4.0 * 0.25,
            2.0e-6,
            "p=0 at .25",
        );
        close(tone_weight(&at_zero, 1.0), 4.0, 2.0e-6, "p=0 at white");
        // Midpoint exactly one puts everything below luma 1 in the shadow branch.
        let at_one = FilmGrainParameters { midpoint: 1.0, ..weighted };
        close(tone_weight(&at_one, 0.0), 2.0, 2.0e-6, "p=1 at black");
        close(
            tone_weight(&at_one, 0.25),
            2.0 * 0.75 + 3.0 * 0.25,
            2.0e-6,
            "p=1 at .25",
        );
        close(tone_weight(&at_one, 1.0), 4.0, 2.0e-6, "p=1 at white");
    }

    #[test]
    fn stage_b_channel_tone_weights_multiply_the_rgb_balance_basis_sums_into_w() {
        let unit_balances = FilmGrainParameters {
            shadows: 2.0,
            midtones: 3.0,
            highlights: 4.0,
            ..Default::default()
        };
        // With all nine balance weights at their default 1, each channel's
        // basis sum is the partition of unity 1, so W_c == W bit-for-bit.
        for luma in [0.0_f32, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let shared = tone_weight(&unit_balances, luma);
            for channel_weight in channel_tone_weights(&unit_balances, luma) {
                assert_eq!(
                    channel_weight.to_bits(),
                    shared.to_bits(),
                    "unit balances leave W_c == W at luma {luma}"
                );
            }
        }
        // Under monochrome the RGB balance block is ignored: arbitrary balance
        // weights still yield W_c == W exactly.
        let mono_ignores_balance = FilmGrainParameters {
            monochrome: true,
            red_shadows: 5.0,
            red_midtones: 0.0,
            red_highlights: 2.0,
            green_shadows: 0.0,
            green_midtones: 5.0,
            green_highlights: 0.0,
            blue_shadows: 0.0,
            blue_midtones: 0.0,
            blue_highlights: 5.0,
            ..Default::default()
        };
        for luma in [0.0_f32, 0.1, 0.5, 0.9, 1.0] {
            let shared = tone_weight(&mono_ignores_balance, luma);
            for channel_weight in channel_tone_weights(&mono_ignores_balance, luma) {
                assert_eq!(
                    channel_weight.to_bits(),
                    shared.to_bits(),
                    "monochrome ignores RGB balances at luma {luma}"
                );
            }
        }

        // Per-channel product W_c = W * (s_c*B_S + m_c*B_M + h_c*B_H).
        // p=.5, global weights (2,3,4), channel balances:
        // red (2,1,0), green (1,2,3), blue (0,1,4).
        let parameters = FilmGrainParameters {
            shadows: 2.0,
            midtones: 3.0,
            highlights: 4.0,
            red_shadows: 2.0,
            red_midtones: 1.0,
            red_highlights: 0.0,
            green_shadows: 1.0,
            green_midtones: 2.0,
            green_highlights: 3.0,
            blue_shadows: 0.0,
            blue_midtones: 1.0,
            blue_highlights: 4.0,
            ..Default::default()
        };
        // luma .1: bases [.8,.2,0], W=2.2.
        // luma .5: bases [0,1,0], W=3.
        // luma .9: bases [0,.2,.8], W=3.8.
        for (luma, expected) in [
            (0.1_f32, [3.96_f32, 2.64, 0.44]),
            (0.5, [3.0, 6.0, 3.0]),
            (0.9, [0.76, 10.64, 12.92]),
        ] {
            let weights = channel_tone_weights(&parameters, luma);
            for channel in 0..3 {
                close(
                    weights[channel],
                    expected[channel],
                    2.0e-5,
                    "channel balance product",
                );
            }
        }
        // A channel with all three balance weights zero is cut to W_c = 0
        // across the whole tone triangle.
        let zero_red = FilmGrainParameters {
            red_shadows: 0.0,
            red_midtones: 0.0,
            red_highlights: 0.0,
            ..parameters
        };
        for luma in [0.0_f32, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let weights = channel_tone_weights(&zero_red, luma);
            assert_eq!(weights[0], 0.0, "zero red balance at luma {luma}");
            close(
                weights[1],
                channel_tone_weights(&parameters, luma)[1],
                0.0,
                "green unaffected by zero red balance",
            );
        }
    }

    #[test]
    fn phase_curve_goes_from_linear_to_smootherstep() {
        for t in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            close(lattice_phase(t, 0.0), t, 1.0e-7, "linear phase");
            close(
                lattice_phase(t, 10.0),
                t * t * t * (t * (6.0 * t - 15.0) + 10.0),
                1.0e-7,
                "quintic",
            );
        }
        close(lattice_phase(0.0, 10.0), 0.0, 0.0, "phi(0)");
        close(lattice_phase(1.0, 10.0), 1.0, 0.0, "phi(1)");
        close(
            lattice_phase(0.25, 10.0),
            0.103_515_625,
            1.0e-7,
            "quintic .25",
        );
        // Higher softness bows the interpolation curve toward the smootherstep.
        assert!(lattice_phase(0.25, 10.0) < lattice_phase(0.25, 5.0));
        assert!(lattice_phase(0.25, 5.0) < lattice_phase(0.25, 0.0));
    }

    #[test]
    fn manual_f64_reference_matches_one_coloured_overlay_pixel() {
        // One arbitrary non-symmetric grade in the middle of every range.
        let parameters = FilmGrainParameters {
            intensity: 50.0,
            grain_size: 1.5,
            softness: 4.0,
            aspect_ratio: 0.5,
            red_strength: 2.0,
            green_strength: 0.5,
            blue_strength: 1.5,
            red_size: 2.0,
            green_size: 0.5,
            blue_size: 4.0,
            monochrome: false,
            saturation: 0.5,
            tint_amount: 60.0,
            tint_color: [1.0, 0.5, 0.2],
            blend_mode: FilmGrainBlendMode::Overlay,
            shadows: 0.5,
            midtones: 2.0,
            highlights: 3.0,
            midpoint: 0.45,
            red_shadows: 1.0,
            red_midtones: 1.0,
            red_highlights: 1.0,
            green_shadows: 1.0,
            green_midtones: 1.0,
            green_highlights: 1.0,
            blue_shadows: 1.0,
            blue_midtones: 1.0,
            blue_highlights: 1.0,
            animation_speed: 0.5,
            animation_smoothly: 0.8,
            random_seed: 7.0,
        };
        // frame 1.25 * speed .5 = .625 -> k = 0, f = .625, w = .5.
        let grade = compiled(parameters, 1.25);
        assert_eq!((grade.sample_index(), grade.blend_weight()), (0, 0.5));
        let source = [0.3_f32, 0.6, 1.2, 0.7];
        let x = 3.5_f32;
        let y = 2.5_f32;
        let lattice = FilmGrainLattice::for_grade(&grade);
        let actual = apply_grain_pixel(&grade, &lattice, source, x, y);

        // Independent f64 reference transcribed from the design text.
        let f = |t: f64| {
            let s = 4.0 / 10.0;
            let q = t * t * t * (t * (6.0 * t - 15.0) + 10.0);
            (1.0 - s) * t + s * q
        };
        let lattice_ref = |sx: f64, sy: f64, salt: u32, frame_index: i64| -> f64 {
            let qx = f64::from(x) / sx;
            let qy = f64::from(y) / sy;
            let ix = qx.floor();
            let iy = qy.floor();
            let fx = f(qx - ix);
            let fy = f(qy - iy);
            let ix = (ix as i64) as u32;
            let iy = (iy as i64) as u32;
            let sample = |cx: u32, cy: u32| {
                f64::from(noise_sample(
                    cx,
                    cy,
                    noise_hash(7, frame_index as u32, salt),
                ))
            };
            let v00 = sample(ix, iy);
            let v10 = sample(ix.wrapping_add(1), iy);
            let v01 = sample(ix, iy.wrapping_add(1));
            let v11 = sample(ix.wrapping_add(1), iy.wrapping_add(1));
            let top = v00 + (v10 - v00) * fx;
            let bottom = v01 + (v11 - v01) * fx;
            top + (bottom - top) * fy
        };
        let base = 1.0 + 1.5_f64;
        let aspect = 0.25 + 0.75 * 0.5_f64;
        let sizes = [2.0_f64, 0.5, 4.0];
        let salts = [NOISE_SALT_RED, NOISE_SALT_GREEN, NOISE_SALT_BLUE];
        let mut fields = [0.0_f64; 3];
        for channel in 0..3 {
            let factor = 0.5 + 0.5 * sizes[channel];
            let sx = base * aspect * factor;
            let sy = base * factor / aspect;
            let current = lattice_ref(sx, sy, salts[channel], 0);
            let next = lattice_ref(sx, sy, salts[channel], 1);
            let inverse = 1.0 - 0.5;
            let norm = (inverse * inverse + 0.5 * 0.5_f64).sqrt();
            fields[channel] = (inverse * current + 0.5 * next) / norm;
        }
        let field_luma = 0.2126 * fields[0] + 0.7152 * fields[1] + 0.0722 * fields[2];
        let source_luma = (0.2126 * f64::from(source[0])
            + 0.7152 * f64::from(source[1])
            + 0.0722 * f64::from(source[2]))
        .clamp(0.0, 1.0);
        let midpoint = 0.45_f64;
        let b_s = (1.0 - source_luma / midpoint).clamp(0.0, 1.0);
        let b_h = ((source_luma - midpoint) / (1.0 - midpoint)).clamp(0.0, 1.0);
        let b_m = (1.0 - b_s - b_h).max(0.0);
        let weight = 0.5 * b_s + 2.0 * b_m + 3.0 * b_h;
        let tint_mean = (1.0 + 0.5 + 0.2) / 3.0;
        let strengths = [2.0_f64, 0.5, 1.5];
        let mut expected = [0.0_f64; 3];
        for channel in 0..3 {
            let n = fields[channel];
            let chroma = field_luma + 0.5 * (n - field_luma);
            let tint = 3.0 * ((f64::from([1.0_f32, 0.5, 0.2][channel])) - tint_mean);
            let g = chroma + 0.6 * tint * field_luma;
            let delta = 0.04 * 50.0 * strengths[channel] * weight * g;
            let s = f64::from(source[channel]).clamp(0.0, 1.0);
            expected[channel] = f64::from(source[channel]) + 4.0 * s * (1.0 - s) * delta;
        }
        for channel in 0..3 {
            close(
                actual[channel],
                expected[channel] as f32,
                1.0e-4,
                "overlay channel",
            );
        }
        assert_eq!(actual[3], source[3], "alpha untouched");
        assert!(
            (actual[0] - source[0]).abs() > 1.0e-4,
            "the probe is genuinely grained"
        );
    }

    #[test]
    fn blend_modes_use_the_five_disclosed_equations_and_are_distinct() {
        let base = FilmGrainParameters {
            monochrome: true,
            intensity: 100.0,
            blend_mode: FilmGrainBlendMode::Add,
            ..Default::default()
        };
        let add = compiled(base, 3.0);
        let lattice = FilmGrainLattice::for_grade(&add);
        // Search a dark-source pixel where the additive delta is non-zero.
        let source = [0.1_f32, 0.1, 0.1, 1.0];
        let mut chosen = None;
        for row in 0..16 {
            for column in 0..16 {
                let x = column as f32 + 0.5;
                let y = row as f32 + 0.5;
                let added = apply_grain_pixel(&add, &lattice, source, x, y);
                if (added[0] - source[0]).abs() > 0.01 {
                    chosen = Some((x, y, added));
                    break;
                }
            }
            if chosen.is_some() {
                break;
            }
        }
        let (x, y, added) = chosen.expect("a pixel with a non-zero additive delta");
        let s = source[0];
        let delta = added[0] - source[0];
        let mut outputs = Vec::new();
        for mode in FilmGrainBlendMode::ALL {
            let grade = compiled(FilmGrainParameters { blend_mode: mode, ..base }, 3.0);
            let output = apply_grain_pixel(&grade, &lattice, source, x, y);
            let expected = match mode {
                FilmGrainBlendMode::Film => source[0] + (1.0 - s) * (1.0 - s) * delta,
                FilmGrainBlendMode::Multiply => source[0] * (1.0 + delta),
                FilmGrainBlendMode::Add => source[0] + delta,
                FilmGrainBlendMode::Screen => source[0] + (1.0 - s) * delta,
                FilmGrainBlendMode::Overlay => source[0] + 4.0 * s * (1.0 - s) * delta,
            };
            close(output[0], expected, 1.0e-6, "blend equation");
            outputs.push(output[0].to_bits());
        }
        outputs.sort_unstable();
        outputs.dedup();
        assert_eq!(
            outputs.len(),
            5,
            "the five blend modes are pairwise distinct"
        );

        // Direction claims: film is strongest in shadows, screen is headroom
        // weighted, overlay peaks in midtones and multiply scales with source.
        let film = compiled(
            FilmGrainParameters { blend_mode: FilmGrainBlendMode::Film, ..base },
            3.0,
        );
        let screen = compiled(
            FilmGrainParameters { blend_mode: FilmGrainBlendMode::Screen, ..base },
            3.0,
        );
        let overlay = compiled(
            FilmGrainParameters { blend_mode: FilmGrainBlendMode::Overlay, ..base },
            3.0,
        );
        let multiply = compiled(
            FilmGrainParameters { blend_mode: FilmGrainBlendMode::Multiply, ..base },
            3.0,
        );
        let film_delta = |s: f32| {
            let out = apply_grain_pixel(&film, &lattice, [s, s, s, 1.0], x, y);
            (out[0] - s).abs()
        };
        let screen_delta = |s: f32| {
            let out = apply_grain_pixel(&screen, &lattice, [s, s, s, 1.0], x, y);
            (out[0] - s).abs()
        };
        let overlay_delta = |s: f32| {
            let out = apply_grain_pixel(&overlay, &lattice, [s, s, s, 1.0], x, y);
            (out[0] - s).abs()
        };
        let multiply_delta = |s: f32| {
            let out = apply_grain_pixel(&multiply, &lattice, [s, s, s, 1.0], x, y);
            (out[0] - s).abs()
        };
        assert!(film_delta(0.1) > film_delta(0.9));
        assert!(screen_delta(0.1) > screen_delta(0.9));
        assert!(overlay_delta(0.5) > overlay_delta(0.1) && overlay_delta(0.5) > overlay_delta(0.9));
        assert!(multiply_delta(0.9) > multiply_delta(0.1));
    }

    #[test]
    fn channel_sizes_and_strengths_affect_only_their_channel_at_neutral_defaults() {
        let width = 17usize;
        let height = 11usize;
        let source = grey_frame(width, height, 0.5, 1.0);
        let baseline = {
            let mut frame = source.clone();
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(FilmGrainParameters::default(), 0.0),
            )
            .expect("baseline frame");
            frame
        };
        for (name, parameters, channel) in [
            (
                "red_strength",
                FilmGrainParameters { red_strength: 3.0, ..Default::default() },
                0usize,
            ),
            (
                "green_strength",
                FilmGrainParameters { green_strength: 4.0, ..Default::default() },
                1,
            ),
            (
                "blue_strength",
                FilmGrainParameters { blue_strength: 5.0, ..Default::default() },
                2,
            ),
            (
                "red_size",
                FilmGrainParameters { red_size: 4.0, ..Default::default() },
                0,
            ),
            (
                "green_size",
                FilmGrainParameters { green_size: 3.0, ..Default::default() },
                1,
            ),
            (
                "blue_size",
                FilmGrainParameters { blue_size: 2.0, ..Default::default() },
                2,
            ),
        ] {
            let mut frame = source.clone();
            film_grain_frame_f32(&mut frame, width, height, &compiled(parameters, 0.0))
                .expect("changed frame");
            let mut own_changed = 0usize;
            for (before, after) in baseline.iter().zip(&frame) {
                for other in 0..3 {
                    if other == channel {
                        if before[other].to_bits() != after[other].to_bits() {
                            own_changed += 1;
                        }
                    } else {
                        assert_eq!(
                            before[other].to_bits(),
                            after[other].to_bits(),
                            "{name} must not change channel {other}"
                        );
                    }
                    assert_eq!(before[3].to_bits(), after[3].to_bits(), "{name} alpha");
                }
            }
            assert!(own_changed > 0, "{name} must change its own channel");
        }
    }

    #[test]
    fn monochrome_ignores_colour_controls_but_still_yields_shared_grain() {
        let width = 13usize;
        let height = 9usize;
        let source = grey_frame(width, height, 0.5, 1.0);
        let render = |parameters: FilmGrainParameters| {
            let mut frame = source.clone();
            film_grain_frame_f32(&mut frame, width, height, &compiled(parameters, 0.0))
                .expect("monochrome frame");
            frame
        };
        let mono_default = render(FilmGrainParameters { monochrome: true, ..Default::default() });
        // Every RGB delta is identical for a grey source under one shared field.
        for pixel in &mono_default {
            assert_eq!(pixel[0].to_bits(), pixel[1].to_bits());
            assert_eq!(pixel[1].to_bits(), pixel[2].to_bits());
        }
        assert_ne!(
            mono_default[0], source[0],
            "monochrome grain must be active"
        );

        // RGB strengths, RGB sizes, saturation and the Stage-B RGB balance
        // block are ignored under monochrome.
        let ignored = render(FilmGrainParameters {
            monochrome: true,
            red_strength: 0.0,
            green_strength: 5.0,
            blue_strength: 0.0,
            red_size: 0.0,
            green_size: 5.0,
            blue_size: 2.5,
            saturation: 0.0,
            red_shadows: 5.0,
            red_midtones: 0.0,
            red_highlights: 3.0,
            green_shadows: 0.0,
            green_midtones: 5.0,
            green_highlights: 0.0,
            blue_shadows: 0.0,
            blue_midtones: 1.0,
            blue_highlights: 5.0,
            ..Default::default()
        });
        assert_eq!(
            ignored.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
            mono_default.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
            "monochrome ignores strengths, sizes, saturation and channel balance exactly"
        );

        // Even with every RGB strength at zero, monochrome still has gain 1.
        let zero_strengths = render(FilmGrainParameters {
            monochrome: true,
            red_strength: 0.0,
            green_strength: 0.0,
            blue_strength: 0.0,
            ..Default::default()
        });
        assert_eq!(
            zero_strengths.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>(),
            mono_default.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>()
        );

        // A coloured grade uses independent per-channel lattices instead.
        let coloured = render(FilmGrainParameters::default());
        assert_ne!(
            coloured[0].map(f32::to_bits),
            mono_default[0].map(f32::to_bits)
        );
        assert!(coloured.iter().any(|pixel| pixel[0] != pixel[1] || pixel[1] != pixel[2]));

        // A coloured tint still shifts the shared scalar field under monochrome.
        let tinted = render(FilmGrainParameters {
            monochrome: true,
            tint_color: [1.0, 0.0, 0.0],
            ..Default::default()
        });
        assert_ne!(
            tinted[0].map(f32::to_bits),
            mono_default[0].map(f32::to_bits),
            "monochrome tint still modulates the shared field"
        );
    }

    #[test]
    fn saturation_and_tint_shape_chroma_with_neutral_white() {
        let width = 32usize;
        let height = 24usize;
        let source = grey_frame(width, height, 0.5, 1.0);
        let additive = |parameters: FilmGrainParameters| {
            let mut frame = source.clone();
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(
                    FilmGrainParameters {
                        blend_mode: FilmGrainBlendMode::Add,
                        intensity: 100.0,
                        ..parameters
                    },
                    0.0,
                ),
            )
            .expect("additive frame");
            frame
        };
        let max_span = |frame: &[[f32; 4]]| -> f32 {
            frame
                .iter()
                .map(|pixel| {
                    let high = pixel[0].max(pixel[1]).max(pixel[2]);
                    let low = pixel[0].min(pixel[1]).min(pixel[2]);
                    high - low
                })
                .fold(0.0_f32, f32::max)
        };
        let neutral = additive(FilmGrainParameters::default());
        let unsaturated = additive(FilmGrainParameters { saturation: 0.0, ..Default::default() });
        let doubled = additive(FilmGrainParameters { saturation: 2.0, ..Default::default() });
        assert_eq!(
            max_span(&unsaturated),
            0.0,
            "saturation 0 yields chroma-free deltas"
        );
        let neutral_span = max_span(&neutral);
        let doubled_span = max_span(&doubled);
        assert!(neutral_span > 1.0e-3, "coloured grain has chroma");
        close(
            doubled_span,
            2.0 * neutral_span,
            1.0e-4,
            "saturation 2 doubles chroma span",
        );

        // White tint at amount 100 is exactly neutral: equal to amount 0.
        let white_zero = additive(FilmGrainParameters { tint_amount: 0.0, ..Default::default() });
        assert_eq!(
            white_zero.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
            neutral.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
            "white tint is neutral at any tint amount"
        );
        // A coloured tint at amount 0 is also neutral, and at amount 100 it
        // shifts chroma away from white.
        let coloured_tint_zero = additive(FilmGrainParameters {
            tint_color: [1.0, 0.0, 0.0],
            tint_amount: 0.0,
            ..Default::default()
        });
        assert_eq!(
            coloured_tint_zero.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
            neutral.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
            "tint amount 0 removes the tint term"
        );
        let coloured_tint =
            additive(FilmGrainParameters { tint_color: [1.0, 0.0, 0.0], ..Default::default() });
        assert_ne!(
            coloured_tint[0].map(f32::to_bits),
            neutral[0].map(f32::to_bits),
            "coloured tint shifts chroma"
        );
        // Red tint pushes red and pulls green/blue relative to white tint.
        assert!(max_span(&coloured_tint) >= neutral_span);
    }

    #[test]
    fn tone_controls_change_the_luma_probe_amplitude() {
        let width = 16usize;
        let height = 16usize;
        let additive_span = |luma: f32, parameters: FilmGrainParameters| -> f32 {
            let mut frame = grey_frame(width, height, luma, 1.0);
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(
                    FilmGrainParameters {
                        monochrome: true,
                        blend_mode: FilmGrainBlendMode::Add,
                        intensity: 100.0,
                        ..parameters
                    },
                    0.0,
                ),
            )
            .expect("luma probe");
            frame.iter().map(|pixel| (pixel[0] - luma).abs()).fold(0.0_f32, f32::max)
        };
        // Shadow-only weighting: y=.1 gives B_S=.8, so doubling shadows doubles W.
        let shadow_one = additive_span(
            0.1,
            FilmGrainParameters {
                shadows: 1.0,
                midtones: 0.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        let shadow_two = additive_span(
            0.1,
            FilmGrainParameters {
                shadows: 2.0,
                midtones: 0.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        assert!(shadow_one > 1.0e-3);
        close(
            shadow_two,
            2.0 * shadow_one,
            2.0e-4,
            "shadows scale the amplitude",
        );

        // Midtone-only weighting: y=.5 gives B_M=1.
        let mid_one = additive_span(
            0.5,
            FilmGrainParameters {
                shadows: 0.0,
                midtones: 1.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        let mid_two = additive_span(
            0.5,
            FilmGrainParameters {
                shadows: 0.0,
                midtones: 2.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        assert!(mid_one > 1.0e-3);
        close(
            mid_two,
            2.0 * mid_one,
            2.0e-4,
            "midtones scale the amplitude",
        );

        // Highlight-only weighting: y=.9 gives B_H=.8.
        let high_one = additive_span(
            0.9,
            FilmGrainParameters {
                shadows: 0.0,
                midtones: 0.0,
                highlights: 1.0,
                ..Default::default()
            },
        );
        let high_two = additive_span(
            0.9,
            FilmGrainParameters {
                shadows: 0.0,
                midtones: 0.0,
                highlights: 2.0,
                ..Default::default()
            },
        );
        assert!(high_one > 1.0e-3);
        close(
            high_two,
            2.0 * high_one,
            2.0e-4,
            "highlights scale the amplitude",
        );

        // Midpoint splits the triangle: at y=.25, p=.5 has B_S=.5 while p=.25
        // sends the luma to the midtones, so shadows-only W drops to zero.
        let split_mid = additive_span(
            0.25,
            FilmGrainParameters {
                midpoint: 0.5,
                shadows: 2.0,
                midtones: 0.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        let split_low = additive_span(
            0.25,
            FilmGrainParameters {
                midpoint: 0.25,
                shadows: 2.0,
                midtones: 0.0,
                highlights: 0.0,
                ..Default::default()
            },
        );
        assert!(split_mid > 1.0e-3);
        assert_eq!(
            split_low, 0.0,
            "midpoint .25 sends y=.25 to the zero-weighted midtones"
        );
    }

    #[test]
    fn rgb_tone_balance_controls_are_channel_specific_and_tone_weighted() {
        fn balance_mut(
            parameters: &mut FilmGrainParameters,
            channel: usize,
            tone: usize,
        ) -> &mut f32 {
            match (channel, tone) {
                (0, 0) => &mut parameters.red_shadows,
                (0, 1) => &mut parameters.red_midtones,
                (0, 2) => &mut parameters.red_highlights,
                (1, 0) => &mut parameters.green_shadows,
                (1, 1) => &mut parameters.green_midtones,
                (1, 2) => &mut parameters.green_highlights,
                (2, 0) => &mut parameters.blue_shadows,
                (2, 1) => &mut parameters.blue_midtones,
                (2, 2) => &mut parameters.blue_highlights,
                _ => unreachable!("channel/tone index"),
            }
        }
        let width = 12usize;
        let height = 8usize;
        let render = |luma: f32, parameters: FilmGrainParameters| -> Vec<[f32; 4]> {
            let mut frame = grey_frame(width, height, luma, 1.0);
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(
                    FilmGrainParameters {
                        blend_mode: FilmGrainBlendMode::Add,
                        intensity: 100.0,
                        animation_speed: 0.0,
                        ..parameters
                    },
                    0.0,
                ),
            )
            .expect("RGB balance probe");
            frame
        };
        let bits = |frame: &[[f32; 4]]| {
            frame.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>()
        };
        let channel_names = ["red", "green", "blue"];
        let tone_names = ["shadows", "midtones", "highlights"];
        // Pick a probe luma where the targeted basis is 0.8 at midpoint .5:
        // y=.1 -> B_S=.8, y=.4 -> B_M=.8, y=.9 -> B_H=.8. Raising that one
        // balance weight from 1 to 2 therefore multiplies its channel's delta
        // by 1 + 0.8 = 1.8 while leaving the other two channels bit-identical.
        let probe_lumas = [0.1_f32, 0.4, 0.9];
        for channel in 0..3 {
            for tone in 0..3 {
                let luma = probe_lumas[tone];
                let source = grey_frame(width, height, luma, 1.0);
                let baseline = render(luma, FilmGrainParameters::default());
                let mut raised = FilmGrainParameters::default();
                *balance_mut(&mut raised, channel, tone) = 2.0;
                let changed = render(luma, raised);
                let mut own_changed = 0usize;
                for (before, after) in baseline.iter().zip(&changed) {
                    for other in 0..3 {
                        if other == channel {
                            if before[other].to_bits() != after[other].to_bits() {
                                own_changed += 1;
                            }
                        } else {
                            assert_eq!(
                                before[other].to_bits(),
                                after[other].to_bits(),
                                "{}_{} must not change channel {}",
                                channel_names[channel],
                                tone_names[tone],
                                other
                            );
                        }
                    }
                    assert_eq!(
                        before[3].to_bits(),
                        after[3].to_bits(),
                        "{}_{} alpha",
                        channel_names[channel],
                        tone_names[tone]
                    );
                }
                assert!(
                    own_changed > 0,
                    "{}_{} must change its own channel",
                    channel_names[channel],
                    tone_names[tone]
                );
                let mut scaled_pixels = 0usize;
                for ((input, before), after) in source.iter().zip(&baseline).zip(&changed) {
                    let baseline_delta = before[channel] - input[channel];
                    if baseline_delta.abs() > 1.0e-4 {
                        let ratio = (after[channel] - input[channel]) / baseline_delta;
                        close(ratio, 1.8, 2.0e-4, "basis sum times the shared tone weight");
                        scaled_pixels += 1;
                    }
                }
                assert!(scaled_pixels > 0, "probe has a nonzero own-channel delta");
            }
        }
        // Tone specificity: at a shadow probe the highlight balances have a
        // zero basis and therefore no effect at all; at a highlight probe the
        // shadow balances likewise do nothing.
        for (luma, inert_tone) in [(0.1_f32, 2usize), (0.9, 0usize)] {
            let baseline = bits(&render(luma, FilmGrainParameters::default()));
            for (channel, channel_name) in channel_names.iter().enumerate() {
                let mut inert = FilmGrainParameters::default();
                *balance_mut(&mut inert, channel, inert_tone) = 5.0;
                assert_eq!(
                    bits(&render(luma, inert)),
                    baseline,
                    "{}_{} has zero basis at luma {}",
                    channel_name,
                    tone_names[inert_tone],
                    luma
                );
            }
        }
    }

    #[test]
    fn lattice_size_softness_and_aspect_change_the_shared_field() {
        let width = 48usize;
        let height = 48usize;
        let source = grey_frame(width, height, 0.5, 1.0);
        let render = |parameters: FilmGrainParameters| -> Vec<[f32; 4]> {
            let mut frame = source.clone();
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(
                    FilmGrainParameters {
                        monochrome: true,
                        blend_mode: FilmGrainBlendMode::Add,
                        intensity: 100.0,
                        ..parameters
                    },
                    0.0,
                ),
            )
            .expect("field frame");
            frame
        };
        let adjacent_means = |frame: &[[f32; 4]]| -> (f32, f32) {
            let mut horizontal = 0.0_f32;
            let mut vertical = 0.0_f32;
            let mut count_h = 0usize;
            let mut count_v = 0usize;
            for row in 1..height - 1 {
                for column in 1..width - 1 {
                    let here = frame[row * width + column][0];
                    horizontal += (here - frame[row * width + column + 1][0]).abs();
                    vertical += (here - frame[(row + 1) * width + column][0]).abs();
                    count_h += 1;
                    count_v += 1;
                }
            }
            (horizontal / count_h as f32, vertical / count_v as f32)
        };

        // Larger grain cells => smaller pixel-to-pixel step (higher correlation).
        let small = render(FilmGrainParameters { grain_size: 1.0, ..Default::default() });
        let large = render(FilmGrainParameters { grain_size: 8.0, ..Default::default() });
        let (small_x, small_y) = adjacent_means(&small);
        let (large_x, large_y) = adjacent_means(&large);
        assert!(
            large_x < small_x,
            "grain_size 8 is more correlated in x than 1"
        );
        assert!(
            large_y < small_y,
            "grain_size 8 is more correlated in y than 1"
        );

        // Aspect > 1 stretches horizontal cells and shrinks vertical ones.
        let stretched = render(FilmGrainParameters { aspect_ratio: 4.0, ..Default::default() });
        let squeezed = render(FilmGrainParameters { aspect_ratio: 0.25, ..Default::default() });
        let (stretch_x, stretch_y) = adjacent_means(&stretched);
        let (squeeze_x, squeeze_y) = adjacent_means(&squeezed);
        assert!(stretch_x < squeeze_x, "aspect 4 stretches the x lattice");
        assert!(stretch_y > squeeze_y, "aspect 4 shrinks the y lattice");
        assert!(stretch_y / stretch_x > squeeze_y / squeeze_x);

        // Softness 0 (linear) vs 10 (quintic) changes the interpolation at the
        // same lattice coordinates; both remain active grain fields.
        let linear = render(FilmGrainParameters { softness: 0.0, ..Default::default() });
        let smooth = render(FilmGrainParameters { softness: 10.0, ..Default::default() });
        assert!(linear
            .iter()
            .zip(&smooth)
            .any(|(left, right)| left[0].to_bits() != right[0].to_bits()));
        assert!(linear.iter().any(|pixel| (pixel[0] - 0.5).abs() > 1.0e-3));
        assert!(smooth.iter().any(|pixel| (pixel[0] - 0.5).abs() > 1.0e-3));
    }

    #[test]
    fn animation_speed_smoothness_and_seed_are_deterministic_and_effective() {
        let width = 24usize;
        let height = 18usize;
        let source = grey_frame(width, height, 0.5, 1.0);
        let render = |parameters: FilmGrainParameters, frame_coordinate: f64| -> Vec<[f32; 4]> {
            let mut frame = source.clone();
            film_grain_frame_f32(
                &mut frame,
                width,
                height,
                &compiled(parameters, frame_coordinate),
            )
            .expect("animated frame");
            frame
        };
        let bits = |frame: &[[f32; 4]]| {
            frame.iter().map(|pixel| pixel.map(f32::to_bits)).collect::<Vec<_>>()
        };
        let mono = FilmGrainParameters {
            monochrome: true,
            blend_mode: FilmGrainBlendMode::Add,
            intensity: 100.0,
            ..Default::default()
        };
        // speed = 1 changes the pattern at every integer frame; speed = 0 freezes it.
        let moving = FilmGrainParameters { animation_speed: 1.0, ..mono };
        let frozen = FilmGrainParameters { animation_speed: 0.0, ..mono };
        let moving_zero = render(moving, 0.0);
        let moving_one = render(moving, 1.0);
        assert_ne!(
            bits(&moving_zero),
            bits(&moving_one),
            "speed 1 changes frame pattern"
        );
        assert_eq!(
            bits(&render(frozen, 0.0)),
            bits(&render(frozen, 1.0)),
            "speed 0 freezes the pattern"
        );
        // speed .5 at frame 1 is the sub-frame fade: smoothness 0 holds k=0;
        // smoothness 1 blends k=0 and k=1 and differs from both endpoints.
        let half = FilmGrainParameters { animation_speed: 0.5, ..mono };
        let half_step = FilmGrainParameters { animation_smoothly: 1.0, ..half };
        let held = render(half, 1.0);
        assert_eq!(
            bits(&held),
            bits(&render(half, 0.0)),
            "speed .5 smoothness 0 holds"
        );
        let faded = render(half_step, 1.0);
        assert_ne!(bits(&faded), bits(&held), "smoothness 1 fades to k+1");
        assert_ne!(bits(&faded), bits(&render(half_step, 0.0)));
        assert_ne!(bits(&faded), bits(&render(half_step, 2.0)));
        // Seeds 0 and 1 differ deterministically and repeat.
        let seed_one = FilmGrainParameters { random_seed: 1.0, ..moving };
        let seed_zero = render(moving, 0.0);
        let seeded = render(seed_one, 0.0);
        assert_ne!(bits(&seed_zero), bits(&seeded));
        assert_eq!(bits(&seeded), bits(&render(seed_one, 0.0)));
        // A negative frame coordinate is handled and deterministic; at -0.25
        // the smooth fade blends k=-1 and k=0 (w=.75) rather than holding.
        let moving_smooth = FilmGrainParameters { animation_smoothly: 1.0, ..moving };
        let negative = render(moving_smooth, -0.25);
        assert_eq!(bits(&negative), bits(&render(moving_smooth, -0.25)));
        assert_ne!(bits(&negative), bits(&seed_zero));
        assert_ne!(bits(&negative), bits(&render(moving, -0.25)));
    }

    #[test]
    fn alpha_hdr_negative_and_non_finite_pixels_are_handled_as_specified() {
        let grade = compiled(
            FilmGrainParameters {
                monochrome: true,
                blend_mode: FilmGrainBlendMode::Add,
                intensity: 100.0,
                ..Default::default()
            },
            0.0,
        );
        let mut frame = vec![
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 1.0],
            [0.5, 0.5, f32::NEG_INFINITY, 1.0],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, 0.0],
            [0.5, 0.5, 0.5, -0.25],
            [0.5, 0.5, 0.5, 1.0],
            [2.5, -0.5, 1.5, 0.25],
            [0.25, 0.25, 0.25, 2.0],
            [0.25, 0.25, 0.25, 1.0e-30],
        ];
        let before = frame.clone();
        film_grain_frame_f32(&mut frame, 10, 1, &grade).expect("safety frame");
        for index in 0..6 {
            let original = before[index];
            let actual = frame[index];
            assert_eq!(
                actual.map(f32::to_bits),
                original.map(f32::to_bits),
                "pixel {index} with non-finite or non-positive alpha must be untouched"
            );
        }
        // Straight RGB alpha is always preserved exactly, including HDR and
        // negative source RGB and alpha-values above one.
        for index in 6..10 {
            assert_eq!(
                frame[index][3].to_bits(),
                before[index][3].to_bits(),
                "alpha {index}"
            );
        }
        // Positive tiny alpha (1e-30) still renders: it is not treated as
        // transparent, and its alpha stays exactly 1e-30.
        let mut tiny_alpha = vec![[0.25_f32, 0.25, 0.25, 1.0e-30]; 64];
        let tiny_before = tiny_alpha.clone();
        film_grain_frame_f32(&mut tiny_alpha, 8, 8, &grade).expect("tiny alpha");
        assert!(tiny_alpha
            .iter()
            .zip(&tiny_before)
            .all(|(after, before)| after[3].to_bits() == before[3].to_bits()));
        assert!(tiny_alpha
            .iter()
            .zip(&tiny_before)
            .any(|(after, before)| after[0].to_bits() != before[0].to_bits()));

        // A full HDR/negative sweep proves the output is not clamped: Add mode
        // adds the signed grain directly to a 1.5 source and a -0.5 source.
        let mut hdr = vec![[1.5_f32, 1.5, 1.5, 1.0]; 64];
        film_grain_frame_f32(&mut hdr, 8, 8, &grade).expect("hdr frame");
        assert!(hdr.iter().any(|pixel| pixel[0] > 1.5), "no clamp above 1");
        assert!(
            hdr.iter().any(|pixel| pixel[0] < 1.5),
            "signed grain also subtracts"
        );
        let mut negative = vec![[-0.5_f32, -0.5, -0.5, 1.0]; 64];
        film_grain_frame_f32(&mut negative, 8, 8, &grade).expect("negative frame");
        assert!(
            negative.iter().any(|pixel| pixel[0] < -0.5),
            "no clamp below 0"
        );

        // A 1x1 frame is processed; bad geometry reports the typed error.
        let mut single = [[0.5_f32, 0.5, 0.5, 1.0]];
        film_grain_frame_f32(&mut single, 1, 1, &grade).expect("1x1 frame");
        assert_ne!(single[0], [0.5_f32, 0.5, 0.5, 1.0]);
        for (width, height, len) in [(0usize, 1usize, 0usize), (2, 2, 3), (2, 0, 0)] {
            let mut buffer = vec![[0.0_f32; 4]; len];
            assert_eq!(
                film_grain_frame_f32(&mut buffer, width, height, &grade),
                Err(FilmGrainError::FrameDimensions),
                "{width}x{height} vs {len}"
            );
        }
        // An identity grade never touches the buffer, including odd values.
        let identity = compiled(
            FilmGrainParameters { intensity: 0.0, ..Default::default() },
            0.0,
        );
        let mut untouched = before.clone();
        film_grain_frame_f32(&mut untouched, 10, 1, &identity).expect("identity frame");
        assert_eq!(
            untouched.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
            before.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn region_apply_matches_full_frame_and_reports_bad_geometry() {
        let width = 11usize;
        let height = 7usize;
        let source: Vec<[f32; 4]> = (0..width * height)
            .map(|index| {
                let x = (index % width) as f32 / width as f32;
                let y = (index / width) as f32 / height as f32;
                [
                    0.1 + 0.8 * x,
                    0.2 + 0.6 * y,
                    0.3 + 0.3 * x * y,
                    1.0 - 0.5 * x,
                ]
            })
            .collect();
        let grade = compiled(
            FilmGrainParameters {
                animation_speed: 0.5,
                animation_smoothly: 0.75,
                ..Default::default()
            },
            2.0,
        );
        let mut full = source.clone();
        film_grain_frame_f32(&mut full, width, height, &grade).expect("full frame");
        let region =
            crate::adjustment::EffectRasterRegion::new(width as u32, height as u32, 3, 2, 5, 4);
        let mut buffer: Vec<[f32; 4]> = (0..4)
            .flat_map(|local_y| {
                let row = 2 + local_y;
                source[row * width + 3..row * width + 8].to_vec()
            })
            .collect();
        let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
        assert_eq!(
            apply_film_grain_f32_region_controlled(&mut buffer, region, grade, &mut checkpoint,),
            Ok(true)
        );
        for local_y in 0..4 {
            for local_x in 0..5 {
                let local = buffer[local_y * 5 + local_x];
                let global = full[(2 + local_y) * width + 3 + local_x];
                assert_eq!(
                    local.map(f32::to_bits),
                    global.map(f32::to_bits),
                    "region pixel ({local_x},{local_y}) must use frame-absolute coordinates"
                );
            }
        }

        // Invalid geometry returns false without touching the buffer.
        let mut wrong = vec![[7.0_f32; 4]; 3];
        assert_eq!(
            apply_film_grain_f32_region_controlled(&mut wrong, region, grade, &mut checkpoint,),
            Ok(false)
        );
        assert_eq!(wrong, vec![[7.0_f32; 4]; 3]);
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert_eq!(
            apply_film_grain_f32_region_controlled(
                &mut empty,
                crate::adjustment::EffectRasterRegion::new(11, 7, 3, 2, 0, 0),
                grade,
                &mut checkpoint,
            ),
            Ok(false)
        );

        // Checkpoint errors abort before publishing the private buffer.
        let mut abort = buffer.clone();
        let mut calls = 0usize;
        let mut stop = || {
            calls += 1;
            if calls == 2 {
                Err("stop")
            } else {
                Ok(())
            }
        };
        assert_eq!(
            apply_film_grain_f32_region_controlled(&mut abort, region, grade, &mut stop),
            Err("stop")
        );
        assert_eq!(calls, 2, "start checkpoint plus the first 4096-pixel chunk");
    }
}
