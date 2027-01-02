//! Clean-room luma keying matte kernel (`KEY-12`).
//!
//! This module turns straight scene-linear RGBA samples into a coverage plane:
//! every output pixel is `[0.0, 0.0, 0.0, coverage]` with `coverage` inside
//! `[0, 1]`. It is an `AlphaMask` producer, like [`crate::chroma_key`], so it
//! never emits colour and never multiplies the source alpha into the matte:
//! the graph's `MaskOp::Add` applies `source.a * matte` exactly once.
//!
//! # Luma and the four key types
//!
//! For a straight sample `rgb`, the scalar luma is the fixed scene-linear
//! Rec.709 value
//!
//! ```text
//! Y = clamp(0.2126 r + 0.7152 g + 0.0722 b, 0.0, 1.0)    // f32
//! L = 255.0 * Y
//! ```
//!
//! `keep_raw(level)` takes `Y` (the value [`level`] returns) and compares the
//! code-level `L = 255.0 * Y` against the stored threshold `T` and tolerance
//! `tol`, both already in code levels:
//!
//! | key type | retained (coverage 1) | keyed (coverage 0) |
//! |---|---|---|
//! | `brighter` | `L <= T` | `L > T` |
//! | `darker` | `L >= T` | `L < T` |
//! | `similar` | `abs(L - T) > tol` | `abs(L - T) <= tol` |
//! | `dissimilar` | `abs(L - T) <= tol` | `abs(L - T) > tol` |
//!
//! Equality therefore belongs to the retained side for the two directional
//! types, and the tolerance boundary belongs inclusively to the band. Tolerance
//! is ignored by `brighter` and `darker`; it is still validated, stored, and
//! included in [`LumaKeyMattePrepared::semantic_fingerprint`] so changing it
//! cannot reuse a stale cache entry.
//!
//! A NaN luma is never retained by any type (every comparison against NaN is
//! false). Frames are otherwise assumed to be finite straight samples; the
//! kernel does not validate frames or repair non-finite channels.
//!
//! # Existing transparency
//!
//! The binary predicate field used by the geometry is
//!
//! ```text
//! P = 1  iff  alpha > 0  AND  keep_raw(Y)
//! ```
//!
//! The positive-coverage test is [`crate::coverage::has_positive_coverage`].
//! Luma is only evaluated for pixels with positive coverage, so the hidden RGB
//! of a zero-alpha pixel is never sampled and can never seed thinning or
//! dilation. `coverage` below is the matte `Tthin`; the source alpha is not
//! applied here.
//!
//! # Signed-distance edge thinning
//!
//! For each sample centre `p = (x, y)` in the frame, with the frame exterior
//! absent (never filled with an opposite value):
//!
//! ```text
//! d(p) = +min |p - q| over P(q) = 0   when P(p) = 1
//!      = -min |p - q| over P(q) = 1   when P(p) = 0
//! ```
//!
//! over integer sample centres `q` inside the frame, with `+inf`/`-inf` when no
//! opposite sample exists. The signed boundary distance is
//! `s = sign(d) * (|d| - 0.5)`, which yields the two branch forms
//!
//! ```text
//! P = 1:  Tthin = clamp(d - S, 0.0, 1.0)
//! P = 0:  Tthin = clamp(1.0 - d - S, 0.0, 1.0)
//! ```
//!
//! with `S = thin_pixels`, and `Tthin = P` exactly when `S == 0`. Positive `S`
//! erodes the retained mask, negative `S` dilates it into keyed samples, and a
//! fractional `S` produces a linear sub-pixel boundary ramp. Distances are
//! Euclidean over the sample-centre lattice, not Manhattan or a square count.
//!
//! With `h = 0` for `S == 0` and `h = floor(|S|) + 1` otherwise, every output
//! pixel depends only on predicate bits inside its `[-h, h] x [-h, h]` square.
//! Because `|S| <= 5`, `h <= 6` (a 13x13 neighbourhood). Offsets outside the
//! square are either out of the frame or necessarily clamp the branch to its
//! saturated value, so searching that square is exact. Ties for the minimum
//! distance produce the same scalar regardless of traversal order.
//!
//! # Tiles, ROI, halo, and scratch
//!
//! [`required_input_halo_pixels`](LumaKeyMattePrepared::required_input_halo_pixels)
//! reports `h`. A tile executor must supply that many real source pixels on
//! each side of the requested output rectangle (clipped only at the true frame
//! boundary).
//!
//! * [`apply_luma_key_matte_rgba_f32_controlled`] treats the supplied buffer as
//!   a complete frame with origin `(0, 0)`. It is also the tile kernel when the
//!   planner hands it the already-expanded band as the tile buffer: the
//!   requested output pixels then see all their real neighbours, while the
//!   band's outer ring may be wrong and is cropped away by the caller.
//! * [`luma_key_mask_roi`] computes scalar coverage for an arbitrary rectangle
//!   of a full, immutable source frame. It reads the real frame only (clipping
//!   the halo at the true frame boundary) and returns a fresh row-major vector
//!   of length `roi.width() * roi.height()`, never touching anything outside
//!   the rectangle. One-by-one tiles, strips, and non-aligned tile grids
//!   therefore reproduce the full-frame bits.
//!
//! For `S != 0` the only scratch besides the output is a bit per sample of
//! the clipped band, rounded up to whole bytes. `S == 0` needs no scratch.
//! Every size computation is checked and every scratch/output vector is
//! reserved with `try_reserve_exact`; failures surface as typed
//! [`LumaKeyMatteError`] variants instead of panicking or aborting. The caller's
//! checkpoint is polled at entry, at deterministic 4096-pixel chunks while the
//! predicate field is built and the output is written, and once after the work.
//! A checkpoint error is returned unchanged. A failed call may have partially
//! overwritten the destination; callers own the private buffer and must not
//! publish it.

use crate::coverage::has_positive_coverage;
use crate::EffectPixelRoi;

/// Domain separator used by [`LumaKeyMattePrepared::semantic_fingerprint`].
pub const LUMA_KEY_MATTE_FINGERPRINT_DOMAIN: &[u8] = b"mondrian.luma-key-matte.v1";

/// Inclusive upper authored level for threshold and tolerance.
const LEVEL_MAX: f64 = 255.0;
/// Inclusive authored minimum for the signed edge thin radius.
const THIN_MIN: f64 = -5.0;
/// Inclusive authored maximum for the signed edge thin radius.
const THIN_MAX: f64 = 5.0;
/// Pixel chunk between cooperative checkpoints.
const CHECKPOINT_PIXELS: usize = 4096;

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

/// The four semantic luma key types.
///
/// The variant order is the semantic/menu order used by the workbook dialect;
/// it is not a recovered host ordinal. `key()` returns the stable serialized
/// option string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LumaKeyType {
    /// Key out pixels brighter than the threshold; retain `L <= T`.
    Brighter,
    /// Key out pixels darker than the threshold; retain `L >= T`.
    Darker,
    /// Key out the inclusive tolerance band; retain `abs(L - T) > tol`.
    Similar,
    /// Key out everything outside the tolerance band; retain `abs(L - T) <= tol`.
    Dissimilar,
}

impl LumaKeyType {
    /// Every key type in semantic/menu order.
    pub const ALL: [Self; 4] = [
        Self::Brighter,
        Self::Darker,
        Self::Similar,
        Self::Dissimilar,
    ];

    /// Stable serialized key, independent of translated labels and menu order.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Brighter => "brighter",
            Self::Darker => "darker",
            Self::Similar => "similar",
            Self::Dissimilar => "dissimilar",
        }
    }

    /// Parse an exact serialized key; unknown or differently-cased strings are
    /// rejected, never coerced.
    pub fn from_key(key: &str) -> Result<Self, LumaKeyError> {
        match key {
            "brighter" => Ok(Self::Brighter),
            "darker" => Ok(Self::Darker),
            "similar" => Ok(Self::Similar),
            "dissimilar" => Ok(Self::Dissimilar),
            _ => Err(LumaKeyError::KeyType(key.to_owned())),
        }
    }

    /// Fixed semantic discriminant for [`LumaKeyMattePrepared::semantic_fingerprint`].
    const fn semantic_discriminant(self) -> u8 {
        match self {
            Self::Brighter => 1,
            Self::Darker => 2,
            Self::Similar => 3,
            Self::Dissimilar => 4,
        }
    }
}

impl Default for LumaKeyType {
    /// The workbook default is `darker`, which at threshold 0 retains every
    /// finite clamped luma level.
    fn default() -> Self {
        Self::Darker
    }
}

impl TryFrom<&str> for LumaKeyType {
    type Error = LumaKeyError;

    fn try_from(key: &str) -> Result<Self, Self::Error> {
        Self::from_key(key)
    }
}

/// Invalid authored luma-key control.
///
/// Each variant names the rejected parameter in its `Display` message and
/// carries the offending value for diagnostics.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LumaKeyError {
    /// An unknown key-type string; must be one of the four serialized keys.
    #[error("luma key key_type {0:?} is not one of \"brighter\", \"darker\", \"similar\", \"dissimilar\"")]
    KeyType(String),
    /// Threshold is not finite or outside the inclusive `[0, 255]` range.
    #[error("luma key threshold_levels must be finite and within [0, 255], got {0:?}")]
    ThresholdLevels(f64),
    /// Tolerance is not finite or outside the inclusive `[0, 255]` range.
    #[error("luma key tolerance_levels must be finite and within [0, 255], got {0:?}")]
    ToleranceLevels(f64),
    /// Edge thin is not finite or outside the inclusive `[-5, 5]` range.
    #[error("luma key edge_thin must be finite and within [-5, 5], got {0:?}")]
    EdgeThin(f64),
}

/// Canonicalize a zero-valued `f32` to positive zero.
///
/// `-0.0` and `+0.0` compare equal but have different bit patterns; the
/// prepared value and every hash use positive zero as the only "off" spelling.
#[inline]
fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Validated luma-key controls shared by execution and cache identity.
///
/// Fields are stored as `f32` converted once from authored `f64` values; the
/// threshold and tolerance are code levels in `[0, 255]`, and `thin_pixels` is
/// the signed edge thin radius in output pixels. Feather is deliberately not
/// part of this value: it is the existing graph matte-feather node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LumaKeyMattePrepared {
    key_type: LumaKeyType,
    threshold_level: f32,
    tolerance_level: f32,
    thin_pixels: f32,
}

impl LumaKeyMattePrepared {
    /// Validate authored controls and convert them to `f32` once.
    ///
    /// Hard ranges are inclusive: `threshold_levels` and `tolerance_levels` in
    /// `[0, 255]`, `edge_thin` in `[-5, 5]`. Non-finite values are rejected,
    /// never clamped. `-0.0` (including values that underflow to `f32` negative
    /// zero) canonicalizes to `+0.0`.
    ///
    /// # Errors
    ///
    /// Returns the first invalid field in the fixed order
    /// [`LumaKeyError::ThresholdLevels`], [`LumaKeyError::ToleranceLevels`],
    /// [`LumaKeyError::EdgeThin`]. An invalid key type is rejected earlier by
    /// [`LumaKeyType::from_key`].
    pub fn new(
        key_type: LumaKeyType,
        threshold_levels: f64,
        tolerance_levels: f64,
        edge_thin: f64,
    ) -> Result<Self, LumaKeyError> {
        if !threshold_levels.is_finite() || !(0.0..=LEVEL_MAX).contains(&threshold_levels) {
            return Err(LumaKeyError::ThresholdLevels(threshold_levels));
        }
        if !tolerance_levels.is_finite() || !(0.0..=LEVEL_MAX).contains(&tolerance_levels) {
            return Err(LumaKeyError::ToleranceLevels(tolerance_levels));
        }
        if !edge_thin.is_finite() || !(THIN_MIN..=THIN_MAX).contains(&edge_thin) {
            return Err(LumaKeyError::EdgeThin(edge_thin));
        }
        Ok(Self {
            key_type,
            threshold_level: canonical_zero(threshold_levels as f32),
            tolerance_level: canonical_zero(tolerance_levels as f32),
            thin_pixels: canonical_zero(edge_thin as f32),
        })
    }

    /// The key type.
    #[must_use]
    pub const fn key_type(&self) -> LumaKeyType {
        self.key_type
    }

    /// The threshold in code levels `[0, 255]`.
    #[must_use]
    pub const fn threshold_level(&self) -> f32 {
        self.threshold_level
    }

    /// The tolerance in code levels `[0, 255]`; ignored by directional key
    /// types but still stored and hashed.
    #[must_use]
    pub const fn tolerance_level(&self) -> f32 {
        self.tolerance_level
    }

    /// The signed edge thin radius in output pixels `[-5, 5]`.
    #[must_use]
    pub const fn thin_pixels(&self) -> f32 {
        self.thin_pixels
    }

    /// Rec.709 luma of straight scene-linear RGB, clamped to `[0, 1]`.
    ///
    /// This is an alias of the free function [`level`] for callers that already
    /// hold a prepared value.
    #[inline]
    #[must_use]
    pub fn level(rgb: [f32; 3]) -> f32 {
        luma_level(rgb)
    }

    /// The raw keep predicate for a clamped luma `level` (the value returned
    /// by [`level`]), before any existing-coverage rule.
    ///
    /// `level` is multiplied by `255.0` to code levels and compared with the
    /// stored threshold/tolerance using the exact rules of the module
    /// documentation. `NaN` is never retained.
    #[must_use]
    pub fn keep_raw(&self, level: f32) -> bool {
        let code_levels = 255.0 * level;
        match self.key_type {
            LumaKeyType::Brighter => code_levels <= self.threshold_level,
            LumaKeyType::Darker => code_levels >= self.threshold_level,
            LumaKeyType::Similar => {
                (code_levels - self.threshold_level).abs() > self.tolerance_level
            }
            LumaKeyType::Dissimilar => {
                (code_levels - self.threshold_level).abs() <= self.tolerance_level
            }
        }
    }

    /// Device controls for the same predicate and signed-distance operation.
    /// None writes the selection; Some applies it to the source with the given inversion.
    #[must_use]
    pub fn gpu_controls(&self, apply_inverted: Option<bool>) -> [[u32; 4]; 2] {
        [
            [
                u32::from(self.key_type.semantic_discriminant()),
                self.required_input_halo_pixels(),
                u32::from(apply_inverted.is_some()),
                u32::from(apply_inverted.unwrap_or(false)),
            ],
            [
                self.threshold_level,
                self.tolerance_level,
                self.thin_pixels,
                0.,
            ]
            .map(f32::to_bits),
        ]
    }

    pub(crate) fn scratch_bytes(&self, pixels: usize) -> usize {
        if self.thin_pixels == 0. {
            0
        } else {
            pixels.div_ceil(u8::BITS as usize)
        }
    }

    /// Required real source halo on every side, in output pixels.
    ///
    /// `0` when `thin_pixels == 0`, otherwise `floor(abs(thin_pixels)) + 1`,
    /// which is at most `6` within the validated `[-5, 5]` range.
    #[must_use]
    pub fn required_input_halo_pixels(&self) -> u32 {
        thin_halo(self.thin_pixels) as u32
    }

    /// Stable, deterministic semantic fingerprint for tests and cache keys.
    ///
    /// Explicit FNV-1a over the versioned domain
    /// `mondrian.luma-key-matte.v1`, a zero separator byte, the key type's
    /// semantic discriminant (`1..=4`), and the little-endian bit patterns of
    /// the canonical `f32` threshold, tolerance, and thin radius. Tolerance
    /// participates even for `brighter`/`darker`, where it cannot change the
    /// predicate. The graph operator's own hash still needs its variant tag;
    /// this fingerprint identifies the prepared value only.
    #[must_use]
    pub fn semantic_fingerprint(&self) -> u64 {
        let mut hash = FNV1A_OFFSET_BASIS;
        fnv1a_write(&mut hash, LUMA_KEY_MATTE_FINGERPRINT_DOMAIN);
        fnv1a_write(&mut hash, &[0]);
        fnv1a_write(&mut hash, &[self.key_type.semantic_discriminant()]);
        fnv1a_write(&mut hash, &self.threshold_level.to_bits().to_le_bytes());
        fnv1a_write(&mut hash, &self.tolerance_level.to_bits().to_le_bytes());
        fnv1a_write(&mut hash, &self.thin_pixels.to_bits().to_le_bytes());
        hash
    }
}

impl Default for LumaKeyMattePrepared {
    /// The workbook defaults: `darker`, threshold 0, tolerance 0, thin 0.
    fn default() -> Self {
        Self {
            key_type: LumaKeyType::Darker,
            threshold_level: 0.0,
            tolerance_level: 0.0,
            thin_pixels: 0.0,
        }
    }
}

/// Failure to execute the luma-key matte kernel.
///
/// `E` is the caller's checkpoint error type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LumaKeyMatteError<E> {
    /// The caller's cooperative checkpoint rejected further work.
    Checkpoint(E),
    /// Scratch or output storage could not be reserved.
    AllocationUnavailable {
        /// Exact number of bytes requested.
        required_bytes: usize,
    },
    /// A frame extent or byte size cannot be represented on this target.
    ExtentOverflow,
    /// The supplied pixel buffer holds fewer samples than `width * height`.
    FrameTooSmall {
        /// Number of samples implied by the extent.
        expected: usize,
        /// Number of samples actually supplied.
        actual: usize,
    },
    /// A requested output rectangle is not contained in the frame.
    RoiOutsideFrame {
        /// Requested left edge.
        x: u32,
        /// Requested top edge.
        y: u32,
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
        /// Complete frame width.
        frame_width: usize,
        /// Complete frame height.
        frame_height: usize,
    },
}

impl<E: std::fmt::Display> std::fmt::Display for LumaKeyMatteError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => write!(formatter, "luma key matte checkpoint failed: {error}"),
            Self::AllocationUnavailable { required_bytes } => write!(
                formatter,
                "luma key matte cannot allocate {required_bytes} bytes"
            ),
            Self::ExtentOverflow => formatter.write_str("luma key matte frame extent overflows"),
            Self::FrameTooSmall { expected, actual } => write!(
                formatter,
                "luma key matte buffer has {actual} pixels, expected at least {expected}"
            ),
            Self::RoiOutsideFrame {
                x,
                y,
                width,
                height,
                frame_width,
                frame_height,
            } => write!(
                formatter,
                "luma key matte ROI ({x}, {y}, {width}x{height}) is outside the {frame_width}x{frame_height} frame"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for LumaKeyMatteError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            _ => None,
        }
    }
}

/// Rec.709 luma of straight scene-linear RGB, clamped to `[0, 1]`.
///
/// Evaluated in one fixed order:
/// `clamp(0.2126 * r + 0.7152 * g + 0.0722 * b, 0.0, 1.0)` in `f32`. Alpha is
/// not a parameter; callers pass the straight RGB channels. Negative
/// excursions clamp to `+0.0`, values above one clamp to `1.0`, and a NaN
/// input produces a NaN (which [`LumaKeyMattePrepared::keep_raw`] never
/// retains). Values outside the admitted finite-frame contract are not
/// otherwise repaired.
#[inline]
#[must_use]
pub fn level(rgb: [f32; 3]) -> f32 {
    luma_level(rgb)
}

#[inline]
fn luma_level(rgb: [f32; 3]) -> f32 {
    let weighted = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    canonical_zero(weighted.clamp(0.0, 1.0))
}

/// The binary eligibility field `P`: positive existing coverage and keep.
///
/// Coverage is checked first, so the hidden RGB of a zero-alpha sample is
/// never sampled.
#[inline]
fn predicate(pixel: [f32; 4], prepared: &LumaKeyMattePrepared) -> u8 {
    if !has_positive_coverage(pixel[3]) {
        return 0;
    }
    u8::from(prepared.keep_raw(luma_level([pixel[0], pixel[1], pixel[2]])))
}

#[inline]
fn thin_halo(thin: f32) -> usize {
    if thin == 0.0 {
        0
    } else {
        thin.abs().floor() as usize + 1
    }
}

fn fnv1a_write(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(FNV1A_PRIME);
    }
}

/// Bits identify the class we search for: removed pixels during erosion,
/// retained pixels during dilation. Full-frame and clipped ROI evaluation
/// share the same plane and distance rule, in local coordinates.
struct ThinPlane {
    targets: Vec<u8>,
    width: usize,
    height: usize,
    halo: usize,
    thin: f32,
}

impl ThinPlane {
    fn new<E>(
        width: usize,
        height: usize,
        prepared: &LumaKeyMattePrepared,
    ) -> Result<Self, LumaKeyMatteError<E>> {
        let pixels = width.checked_mul(height).ok_or(LumaKeyMatteError::ExtentOverflow)?;
        let bytes = prepared.scratch_bytes(pixels);
        let mut targets = Vec::new();
        targets
            .try_reserve_exact(bytes)
            .map_err(|_| LumaKeyMatteError::AllocationUnavailable { required_bytes: bytes })?;
        targets.resize(bytes, 0);
        Ok(Self {
            targets,
            width,
            height,
            halo: thin_halo(prepared.thin_pixels),
            thin: prepared.thin_pixels,
        })
    }

    #[inline]
    fn put(&mut self, index: usize, keep: u8) {
        let target = keep ^ u8::from(self.thin > 0.);
        self.targets[index / 8] |= target << (index % 8);
    }

    /// At most 13 bits beginning at any bit offset fit in three bytes.
    /// Clip explicitly so an adjacent row cannot leak across a frame edge.
    #[inline]
    fn row(&self, start: usize, mask: u32) -> u32 {
        let data = &self.targets[start / 8..];
        let word = u32::from_le_bytes([
            data[0],
            data.get(1).copied().unwrap_or(0),
            data.get(2).copied().unwrap_or(0),
            0,
        ]);
        (word >> (start % 8)) & mask
    }

    #[inline]
    fn coverage(&self, x: usize, y: usize) -> f32 {
        let index = y * self.width + x;
        if self.targets[index / 8] & (1 << (index % 8)) != 0 {
            return if self.thin < 0. { 1. } else { 0. };
        }
        let left = x.saturating_sub(self.halo);
        let right = (x + self.halo).min(self.width - 1);
        let mask = (1u32 << (right - left + 1)) - 1;
        let column = (x - left) as u32;
        // Six pixels already saturate both signs at the maximum thin radius.
        let mut best = 36u32;
        for row in y.saturating_sub(self.halo)..=(y + self.halo).min(self.height - 1) {
            let dy = row.abs_diff(y) as u32;
            if dy * dy >= best {
                continue;
            }
            let bits = self.row(row * self.width + left, mask);
            if bits == 0 {
                continue;
            }
            // Find the nearest set bit on either side of the column.
            let before = bits & ((1 << column) - 1);
            let left_distance = (before << (31 - column)).leading_zeros();
            let dx = (bits >> column).trailing_zeros().min(left_distance);
            best = best.min(dy * dy + dx * dx);
            if best == 1 {
                break;
            }
        }
        let distance = (best as f32).sqrt();
        let value = if self.thin > 0. {
            distance - self.thin
        } else {
            1. - distance - self.thin
        };
        canonical_zero(value.clamp(0., 1.))
    }
}

/// Apply the luma-key matte in place, replacing every pixel with
/// `[0.0, 0.0, 0.0, coverage]`.
///
/// The supplied buffer is treated as one complete frame of
/// `width * height` samples with origin `(0, 0)`; only the first
/// `width * height` entries are read or written, and extra tail entries are
/// left untouched. The whole input predicate field is materialized before any
/// pixel is overwritten, so `thin_pixels != 0` always sees the original RGB
/// and alpha of every neighbour. With `thin_pixels == 0` the coverage is
/// exactly `1.0` for eligible pixels and `0.0` otherwise and no scratch is
/// allocated.
///
/// A tile executor may pass the planner-expanded input band as this buffer:
/// requested output pixels then only depend on samples inside the band, and
/// the band's outer ring (which may differ from the full-frame result) is
/// cropped away. For an arbitrary rectangle of a full immutable source, use
/// [`luma_key_mask_roi`] instead.
///
/// # Errors
///
/// * [`LumaKeyMatteError::Checkpoint`] if the caller's checkpoint fails; the
///   destination may be partially overwritten and must not be published.
/// * [`LumaKeyMatteError::ExtentOverflow`] if `width * height` overflows.
/// * [`LumaKeyMatteError::FrameTooSmall`] if the buffer has fewer than
///   `width * height` samples.
/// * [`LumaKeyMatteError::AllocationUnavailable`] if the compact predicate
///   scratch cannot be reserved.
///
/// An empty extent is a valid no-op (after the entry checkpoint).
pub fn apply_luma_key_matte_rgba_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    prepared: &LumaKeyMattePrepared,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), LumaKeyMatteError<E>> {
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
    let Some(pixel_count) = width.checked_mul(height) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    if pixel_count == 0 {
        return Ok(());
    }
    if pixels.len() < pixel_count {
        return Err(LumaKeyMatteError::FrameTooSmall {
            expected: pixel_count,
            actual: pixels.len(),
        });
    }
    let frame = &mut pixels[..pixel_count];
    let thin = prepared.thin_pixels();

    if thin == 0.0 {
        // S == 0 is the exact binary predicate: no scratch, no search.
        for chunk in frame.chunks_mut(CHECKPOINT_PIXELS) {
            checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
            for pixel in chunk {
                let coverage = if predicate(*pixel, prepared) != 0 {
                    1.0
                } else {
                    0.0
                };
                *pixel = [0.0, 0.0, 0.0, coverage];
            }
        }
        checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
        return Ok(());
    }

    let mut plane = ThinPlane::new(width, height, prepared)?;
    for (chunk_index, chunk) in frame.chunks(CHECKPOINT_PIXELS).enumerate() {
        checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
        for (offset, pixel) in chunk.iter().enumerate() {
            plane.put(
                chunk_index * CHECKPOINT_PIXELS + offset,
                predicate(*pixel, prepared),
            );
        }
    }
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;

    // The packed plane is read-only once the predicate is complete. Keep the
    // pre-write cancellation point, then poll for each completed full stride
    // and after any partial tail. This also covers exact stride multiples.
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
    crate::parallel::render_strides_controlled(
        frame,
        CHECKPOINT_PIXELS,
        crate::parallel::worker_count(pixel_count / CHECKPOINT_PIXELS),
        |start, chunk| {
            for (offset, pixel) in chunk.iter_mut().enumerate() {
                let index = start + offset;
                *pixel = [0., 0., 0., plane.coverage(index % width, index / width)];
            }
            Ok::<(), std::convert::Infallible>(())
        },
        |never| match never {},
        || checkpoint().map_err(LumaKeyMatteError::Checkpoint),
    )?;
    if !pixel_count.is_multiple_of(CHECKPOINT_PIXELS) {
        checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
    }
    Ok(())
}

/// Compute scalar matte coverage for one requested rectangle of a full,
/// immutable straight-RGBA frame.
///
/// `source` must contain at least `width * height` straight RGBA samples in
/// row-major order; extra tail entries are ignored. `roi` must be fully
/// contained in the frame (an empty rectangle inside the frame is valid and
/// yields an empty result). The returned vector is row-major for the rectangle
/// only, with `roi.width() * roi.height()` entries; nothing outside the
/// rectangle is written or returned.
///
/// For every requested pixel the predicate field is materialized for the
/// halo-expanded band `[x0 - h, x0 + w + h) x [y0 - h, y0 + h)` clipped to the
/// real frame (`h` from
/// [`required_input_halo_pixels`](LumaKeyMattePrepared::required_input_halo_pixels)),
/// then the signed-distance thinning is evaluated inside that band. Because
/// the band contains every real frame sample within Chebyshev distance `h` of
/// the rectangle, the result for each pixel is bit-identical to the full-frame
/// kernel regardless of how a frame is split into tiles (including one-by-one
/// tiles, strips, and partial edge tiles).
///
/// # Errors
///
/// * [`LumaKeyMatteError::Checkpoint`] if the checkpoint fails.
/// * [`LumaKeyMatteError::ExtentOverflow`] if the frame pixel count or an
///   allocation size overflows.
/// * [`LumaKeyMatteError::FrameTooSmall`] if `source` is shorter than
///   `width * height`.
/// * [`LumaKeyMatteError::RoiOutsideFrame`] if `roi` is not contained in the
///   frame.
/// * [`LumaKeyMatteError::AllocationUnavailable`] if the compact predicate
///   band or the output vector cannot be reserved.
pub fn luma_key_mask_roi<E>(
    source: &[[f32; 4]],
    width: usize,
    height: usize,
    roi: EffectPixelRoi,
    prepared: &LumaKeyMattePrepared,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<f32>, LumaKeyMatteError<E>> {
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
    let Some(frame_pixels) = width.checked_mul(height) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    if source.len() < frame_pixels {
        return Err(LumaKeyMatteError::FrameTooSmall {
            expected: frame_pixels,
            actual: source.len(),
        });
    }
    let right = u64::from(roi.x()) + u64::from(roi.width());
    let bottom = u64::from(roi.y()) + u64::from(roi.height());
    if right > width as u64 || bottom > height as u64 {
        return Err(LumaKeyMatteError::RoiOutsideFrame {
            x: roi.x(),
            y: roi.y(),
            width: roi.width(),
            height: roi.height(),
            frame_width: width,
            frame_height: height,
        });
    }
    let Ok(roi_x) = usize::try_from(roi.x()) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    let Ok(roi_y) = usize::try_from(roi.y()) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    let Ok(roi_width) = usize::try_from(roi.width()) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    let Ok(roi_height) = usize::try_from(roi.height()) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    let Some(output_count) = roi_width.checked_mul(roi_height) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    if output_count == 0 {
        return Ok(Vec::new());
    }
    let Some(output_bytes) = output_count.checked_mul(std::mem::size_of::<f32>()) else {
        return Err(LumaKeyMatteError::ExtentOverflow);
    };
    let mut mask = Vec::new();
    mask.try_reserve_exact(output_count)
        .map_err(|_| LumaKeyMatteError::AllocationUnavailable { required_bytes: output_bytes })?;
    let thin = prepared.thin_pixels();

    if thin == 0.0 {
        let mut written = 0usize;
        for row in roi_y..roi_y + roi_height {
            let row_start = row * width + roi_x;
            for column in 0..roi_width {
                if written.is_multiple_of(CHECKPOINT_PIXELS) {
                    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
                }
                mask.push(f32::from(predicate(source[row_start + column], prepared)));
                written += 1;
            }
        }
        checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
        return Ok(mask);
    }

    // Materialize P only for the halo band that the requested rectangle can
    // observe, clipped at the true frame boundary.
    let halo = thin_halo(thin);
    let band_x0 = roi_x.saturating_sub(halo);
    let band_y0 = roi_y.saturating_sub(halo);
    let band_x1 = roi_x.saturating_add(roi_width).saturating_add(halo).min(width);
    let band_y1 = roi_y.saturating_add(roi_height).saturating_add(halo).min(height);
    let band_width = band_x1 - band_x0;
    let band_height = band_y1 - band_y0;
    let mut plane = ThinPlane::new(band_width, band_height, prepared)?;
    let mut written = 0usize;
    for row in band_y0..band_y1 {
        let row_start = row * width;
        for column in band_x0..band_x1 {
            if written.is_multiple_of(CHECKPOINT_PIXELS) {
                checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
            }
            plane.put(written, predicate(source[row_start + column], prepared));
            written += 1;
        }
    }
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;

    let mut written = 0usize;
    for local_row in 0..roi_height {
        let frame_y = roi_y + local_row;
        for local_column in 0..roi_width {
            if written.is_multiple_of(CHECKPOINT_PIXELS) {
                checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
            }
            let frame_x = roi_x + local_column;
            let coverage = plane.coverage(frame_x - band_x0, frame_y - band_y0);
            mask.push(coverage);
            written += 1;
        }
    }
    checkpoint().map_err(LumaKeyMatteError::Checkpoint)?;
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    fn make_prepared(
        key_type: LumaKeyType,
        threshold_levels: f64,
        tolerance_levels: f64,
        edge_thin: f64,
    ) -> LumaKeyMattePrepared {
        LumaKeyMattePrepared::new(key_type, threshold_levels, tolerance_levels, edge_thin)
            .expect("test controls must be valid")
    }

    /// Darker at threshold 128: white samples are retained (`P = 1`) and black
    /// samples are keyed (`P = 0`), independent of the signed thin radius.
    fn pair_matte(thin: f32) -> LumaKeyMattePrepared {
        make_prepared(LumaKeyType::Darker, 128.0, 0.0, f64::from(thin))
    }

    fn run_in_place(
        pixels: &mut [[f32; 4]],
        width: usize,
        height: usize,
        prepared: &LumaKeyMattePrepared,
    ) {
        let mut checkpoint = || Ok::<(), Infallible>(());
        apply_luma_key_matte_rgba_f32_controlled(pixels, width, height, prepared, &mut checkpoint)
            .expect("test frame must be addressable");
    }

    fn run_roi(
        source: &[[f32; 4]],
        width: usize,
        height: usize,
        roi: EffectPixelRoi,
        prepared: &LumaKeyMattePrepared,
    ) -> Vec<f32> {
        let mut checkpoint = || Ok::<(), Infallible>(());
        luma_key_mask_roi(source, width, height, roi, prepared, &mut checkpoint)
            .expect("test ROI must be addressable")
    }

    fn run_key(
        source: &[[f32; 4]],
        width: usize,
        height: usize,
        key_type: LumaKeyType,
        threshold: f64,
        tolerance: f64,
        edge_thin: f64,
    ) -> Vec<[f32; 4]> {
        let prepared = make_prepared(key_type, threshold, tolerance, edge_thin);
        let mut pixels = source.to_vec();
        run_in_place(&mut pixels, width, height, &prepared);
        pixels
    }

    fn error_of(key_type: LumaKeyType, threshold: f64, tolerance: f64, thin: f64) -> LumaKeyError {
        LumaKeyMattePrepared::new(key_type, threshold, tolerance, thin)
            .expect_err("controls must be rejected")
    }

    fn black() -> [f32; 4] {
        [0.0, 0.0, 0.0, 1.0]
    }

    fn white() -> [f32; 4] {
        [1.0, 1.0, 1.0, 1.0]
    }

    /// Neutral gray whose Rec.709 code-level luma is `code`.
    fn neutral(code: f32, alpha: f32) -> [f32; 4] {
        let scaled = code / 255.0;
        [scaled, scaled, scaled, alpha]
    }

    /// `code / 255.0` in f32; for every integer code `0..=255` this round-trips
    /// through `255.0 * Y` exactly.
    fn code_level(code: f32) -> f32 {
        code / 255.0
    }

    fn alpha_at(pixels: &[[f32; 4]], width: usize, x: usize, y: usize) -> f32 {
        pixels[y * width + x][3]
    }

    fn assert_close(actual: f32, expected: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= 1.0e-6,
            "{label}: expected {expected}, got {actual}"
        );
    }

    fn assert_black_rgb(pixels: &[[f32; 4]]) {
        for (index, pixel) in pixels.iter().enumerate() {
            assert_eq!(
                pixel[0].to_bits(),
                0,
                "pixel {index} red must be canonical +0"
            );
            assert_eq!(
                pixel[1].to_bits(),
                0,
                "pixel {index} green must be canonical +0"
            );
            assert_eq!(
                pixel[2].to_bits(),
                0,
                "pixel {index} blue must be canonical +0"
            );
            assert!(
                (0.0..=1.0).contains(&pixel[3]),
                "pixel {index} coverage {} must be normalized",
                pixel[3]
            );
        }
    }

    fn assert_matte(pixels: &[[f32; 4]], expected: &[bool], label: &str) {
        assert_eq!(pixels.len(), expected.len(), "{label}: pixel count");
        assert_black_rgb(pixels);
        for (index, (pixel, &retained)) in pixels.iter().zip(expected).enumerate() {
            let coverage = if retained { 1.0_f32 } else { 0.0_f32 };
            assert_eq!(
                pixel[3].to_bits(),
                coverage.to_bits(),
                "{label}: pixel {index} coverage"
            );
        }
    }

    fn assert_matte_bits(pixels: &[[f32; 4]], expected: &[f32], label: &str) {
        assert_eq!(pixels.len(), expected.len(), "{label}: pixel count");
        assert_black_rgb(pixels);
        for (index, (pixel, &coverage)) in pixels.iter().zip(expected).enumerate() {
            assert_eq!(
                pixel[3].to_bits(),
                coverage.to_bits(),
                "{label}: pixel {index} coverage bits"
            );
        }
    }

    fn stripe_source(width: usize, height: usize, first_retained_column: usize) -> Vec<[f32; 4]> {
        let mut source = vec![black(); width * height];
        for y in 0..height {
            for x in first_retained_column..width {
                source[y * width + x] = white();
            }
        }
        source
    }

    fn horizontal_mirror(source: &[[f32; 4]], width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut mirrored = vec![[0.0_f32; 4]; width * height];
        for y in 0..height {
            for x in 0..width {
                mirrored[y * width + x] = source[y * width + (width - 1 - x)];
            }
        }
        mirrored
    }

    fn vertical_mirror(source: &[[f32; 4]], width: usize, height: usize) -> Vec<[f32; 4]> {
        let mut mirrored = vec![[0.0_f32; 4]; width * height];
        for y in 0..height {
            for x in 0..width {
                mirrored[y * width + x] = source[(height - 1 - y) * width + x];
            }
        }
        mirrored
    }

    /// A deterministic 23x19 fixture with stripes, a block, an island, carved
    /// holes, an isolated retained sample, semi-transparent samples, tiny
    /// positive alpha, and zero-alpha samples whose hidden RGB is bright or
    /// coloured. It is authored for at least 23x19 samples.
    fn rich_source(width: usize, height: usize) -> Vec<[f32; 4]> {
        assert!(
            width >= 23 && height >= 19,
            "rich fixture needs at least 23x19 samples"
        );
        let mut source = vec![black(); width * height];
        for y in 0..height {
            for x in 0..width {
                let stripe = (x + 2 * y) % 5 < 2;
                let block = (6..=12).contains(&x) && (3..=8).contains(&y);
                let island = (18..=22).contains(&x) && (13..=17).contains(&y);
                let mut retained = stripe || block || island;
                if (x, y) == (9, 5) || (x, y) == (20, 15) {
                    retained = false;
                }
                if (x, y) == (15, 11) {
                    retained = true;
                }
                let mut pixel = if retained { white() } else { black() };
                if (x + y) % 9 == 4 {
                    pixel[3] = 0.5;
                }
                if (x * 3 + y) % 11 == 6 {
                    pixel[3] = 0.25;
                }
                // Hidden RGB at alpha zero: if it were sampled these would be
                // retained instead of keyed.
                if (x, y) == (1, 3) || (x, y) == (5, 15) || (x, y) == (21, 2) {
                    pixel = [1.0, 1.0, 1.0, 0.0];
                }
                if (x, y) == (19, 9) {
                    pixel = [0.9, 0.4, 0.2, 0.0];
                }
                source[y * width + x] = pixel;
            }
        }
        source
    }

    /// Independent Rec.709 luma oracle (same f32 contract, separate code path).
    fn oracle_level(rgb: [f32; 3]) -> f32 {
        let weighted = 0.2126_f32 * rgb[0] + 0.7152_f32 * rgb[1] + 0.0722_f32 * rgb[2];
        let clamped = weighted.clamp(0.0, 1.0);
        if clamped == 0.0 {
            0.0
        } else {
            clamped
        }
    }

    /// Independent predicate oracle: alpha first, then the four polarity rules.
    fn oracle_predicate(source: &[[f32; 4]], prepared: &LumaKeyMattePrepared) -> Vec<u8> {
        source
            .iter()
            .map(|pixel| {
                if pixel[3].is_nan() || pixel[3] <= 0.0 {
                    return 0;
                }
                let code_levels = oracle_level([pixel[0], pixel[1], pixel[2]]) * 255.0;
                let threshold = prepared.threshold_level();
                let tolerance = prepared.tolerance_level();
                let keep = match prepared.key_type() {
                    LumaKeyType::Brighter => code_levels <= threshold,
                    LumaKeyType::Darker => code_levels >= threshold,
                    LumaKeyType::Similar => (code_levels - threshold).abs() > tolerance,
                    LumaKeyType::Dissimilar => (code_levels - threshold).abs() <= tolerance,
                };
                u8::from(keep)
            })
            .collect()
    }

    /// Brute-force full-frame signed-distance oracle: scans every frame sample
    /// for each pixel (no halo bound, no early exit, no scan-order tie-break).
    fn oracle_thin(predicate: &[u8], width: usize, height: usize, thin: f32) -> Vec<f32> {
        let mut coverage = vec![0.0_f32; width * height];
        if thin == 0.0 {
            for (output, &bit) in coverage.iter_mut().zip(predicate) {
                *output = f32::from(bit);
            }
            return coverage;
        }
        for y in 0..height {
            for x in 0..width {
                let retained = predicate[y * width + x] != 0;
                let mut best: Option<u32> = None;
                for other_y in 0..height {
                    for other_x in 0..width {
                        if other_x == x && other_y == y {
                            continue;
                        }
                        if (predicate[other_y * width + other_x] != 0) == retained {
                            continue;
                        }
                        let dx = other_x as i64 - x as i64;
                        let dy = other_y as i64 - y as i64;
                        let squared = (dx * dx + dy * dy) as u32;
                        best = Some(match best {
                            Some(current) => current.min(squared),
                            None => squared,
                        });
                    }
                }
                let value = match best {
                    None => {
                        if retained {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    Some(squared) => {
                        let distance = (squared as f32).sqrt();
                        if retained {
                            (distance - thin).clamp(0.0, 1.0)
                        } else {
                            (1.0 - distance - thin).clamp(0.0, 1.0)
                        }
                    }
                };
                coverage[y * width + x] = if value == 0.0 { 0.0 } else { value };
            }
        }
        coverage
    }

    fn fnv1a_reference(parts: &[&[u8]]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for part in parts {
            for &byte in *part {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }

    /// Separate reference for the fingerprint's domain separation, semantic
    /// discriminant, field order, and little-endian f32 canonical bits.
    fn fingerprint_reference(
        key_type: LumaKeyType,
        threshold: f32,
        tolerance: f32,
        thin: f32,
    ) -> u64 {
        let discriminant = match key_type {
            LumaKeyType::Brighter => 1_u8,
            LumaKeyType::Darker => 2,
            LumaKeyType::Similar => 3,
            LumaKeyType::Dissimilar => 4,
        };
        let separator = [0_u8];
        let discriminant = [discriminant];
        let threshold_bytes = threshold.to_bits().to_le_bytes();
        let tolerance_bytes = tolerance.to_bits().to_le_bytes();
        let thin_bytes = thin.to_bits().to_le_bytes();
        fnv1a_reference(&[
            &b"mondrian.luma-key-matte.v1"[..],
            &separator,
            &discriminant,
            &threshold_bytes,
            &tolerance_bytes,
            &thin_bytes,
        ])
    }

    // ── Type keys and defaults ──────────────────────────────────────────────

    #[test]
    fn luma_key_type_keys_round_trip_and_default_is_darker() {
        let expected = [
            ("brighter", LumaKeyType::Brighter),
            ("darker", LumaKeyType::Darker),
            ("similar", LumaKeyType::Similar),
            ("dissimilar", LumaKeyType::Dissimilar),
        ];
        assert_eq!(LumaKeyType::ALL.len(), 4);
        for (index, (key, key_type)) in expected.into_iter().enumerate() {
            assert_eq!(LumaKeyType::ALL[index], key_type);
            assert_eq!(key_type.key(), key);
            assert_eq!(LumaKeyType::from_key(key), Ok(key_type));
            assert_eq!(LumaKeyType::try_from(key), Ok(key_type));
        }
        assert_eq!(LumaKeyType::default(), LumaKeyType::Darker);
        assert_eq!(LumaKeyType::default().key(), "darker");
        let mut keys: Vec<&str> = LumaKeyType::ALL.iter().map(|key_type| key_type.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 4, "serialized keys must be distinct");
    }

    #[test]
    fn luma_key_type_rejects_unknown_strings_without_coercion() {
        for key in [
            "",
            "Brighter",
            "DARKER",
            " darker",
            "darker ",
            "bright",
            "similar-ish",
            "0",
        ] {
            let error = LumaKeyType::from_key(key).expect_err("unknown key must be rejected");
            assert_eq!(error, LumaKeyError::KeyType(key.to_owned()), "key {key:?}");
            assert!(
                error.to_string().contains("key_type"),
                "display {error} must name key_type"
            );
        }
        assert!(matches!(
            LumaKeyType::try_from("unknown"),
            Err(LumaKeyError::KeyType(ref key)) if key == "unknown"
        ));
    }

    // ── Prepared-value validation ───────────────────────────────────────────

    #[test]
    fn prepared_accepts_inclusive_ranges_and_converts_to_f32_once() {
        for key_type in LumaKeyType::ALL {
            let prepared = LumaKeyMattePrepared::new(key_type, 0.0, 255.0, -5.0)
                .expect("lower threshold, upper tolerance, lower thin are inclusive");
            assert_eq!(prepared.key_type(), key_type);
            assert_eq!(prepared.threshold_level(), 0.0);
            assert_eq!(prepared.tolerance_level(), 255.0);
            assert_eq!(prepared.thin_pixels(), -5.0);
            let prepared = LumaKeyMattePrepared::new(key_type, 255.0, 0.0, 5.0)
                .expect("upper threshold, lower tolerance, upper thin are inclusive");
            assert_eq!(prepared.threshold_level(), 255.0);
            assert_eq!(prepared.tolerance_level(), 0.0);
            assert_eq!(prepared.thin_pixels(), 5.0);
        }
        let prepared = LumaKeyMattePrepared::new(LumaKeyType::Similar, 127.7, 0.1, -4.9)
            .expect("fractional values inside range are legal");
        assert_eq!(prepared.threshold_level(), 127.7_f32);
        assert_eq!(prepared.tolerance_level(), 0.1_f32);
        assert_eq!(prepared.thin_pixels(), -4.9_f32);
        assert_eq!(
            prepared.threshold_level().to_bits(),
            (127.7_f64 as f32).to_bits()
        );
        assert_eq!(
            prepared.tolerance_level().to_bits(),
            (0.1_f64 as f32).to_bits()
        );
        assert_eq!(
            prepared.thin_pixels().to_bits(),
            (-4.9_f64 as f32).to_bits()
        );
    }

    #[test]
    fn prepared_rejects_invalid_threshold_levels() {
        for threshold in [
            -0.0001,
            -1.0,
            -1.0e-300,
            255.0001,
            256.0,
            1.0e9,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let error = error_of(LumaKeyType::Darker, threshold, 20.0, 1.0);
            match &error {
                LumaKeyError::ThresholdLevels(value) => {
                    assert_eq!(
                        value.to_bits(),
                        threshold.to_bits(),
                        "reported threshold bits"
                    );
                }
                other => panic!("expected ThresholdLevels for {threshold:?}, got {other:?}"),
            }
            assert!(error.to_string().contains("threshold_levels"));
        }
    }

    #[test]
    fn prepared_rejects_invalid_tolerance_levels() {
        for tolerance in [
            -0.0001,
            -1.0,
            255.0001,
            256.0,
            1.0e9,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let error = error_of(LumaKeyType::Darker, 100.0, tolerance, 1.0);
            match &error {
                LumaKeyError::ToleranceLevels(value) => {
                    assert_eq!(
                        value.to_bits(),
                        tolerance.to_bits(),
                        "reported tolerance bits"
                    );
                }
                other => panic!("expected ToleranceLevels for {tolerance:?}, got {other:?}"),
            }
            assert!(error.to_string().contains("tolerance_levels"));
        }
    }

    #[test]
    fn prepared_rejects_invalid_edge_thin() {
        for thin in [
            -5.0001,
            -5.1,
            -6.0,
            5.0001,
            5.1,
            6.0,
            1.0e9,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let error = error_of(LumaKeyType::Darker, 100.0, 20.0, thin);
            match &error {
                LumaKeyError::EdgeThin(value) => {
                    assert_eq!(value.to_bits(), thin.to_bits(), "reported thin bits");
                }
                other => panic!("expected EdgeThin for {thin:?}, got {other:?}"),
            }
            assert!(error.to_string().contains("edge_thin"));
        }
    }

    #[test]
    fn prepared_reports_the_first_invalid_field_in_order() {
        assert!(matches!(
            error_of(LumaKeyType::Brighter, -1.0, -2.0, 9.0),
            LumaKeyError::ThresholdLevels(_)
        ));
        assert!(matches!(
            error_of(LumaKeyType::Brighter, 10.0, 300.0, 9.0),
            LumaKeyError::ToleranceLevels(_)
        ));
        assert!(matches!(
            error_of(LumaKeyType::Brighter, 10.0, 20.0, -9.0),
            LumaKeyError::EdgeThin(_)
        ));
    }

    #[test]
    fn prepared_canonicalizes_negative_zero_and_f32_underflow() {
        let positive = make_prepared(LumaKeyType::Darker, 0.0, 0.0, 0.0);
        let negative = make_prepared(LumaKeyType::Darker, -0.0, -0.0, -0.0);
        assert_eq!(positive, negative);
        for prepared in [positive, negative] {
            assert_eq!(prepared.threshold_level().to_bits(), 0);
            assert_eq!(prepared.tolerance_level().to_bits(), 0);
            assert_eq!(prepared.thin_pixels().to_bits(), 0);
            assert_eq!(prepared.required_input_halo_pixels(), 0);
        }
        assert_eq!(
            positive.semantic_fingerprint(),
            negative.semantic_fingerprint()
        );
        // Magnitudes that underflow the single f32 conversion are +0 afterwards.
        let underflow = make_prepared(LumaKeyType::Darker, 1.0e-300, 0.0, -1.0e-300);
        assert_eq!(underflow, positive);
        assert_eq!(
            underflow.semantic_fingerprint(),
            positive.semantic_fingerprint()
        );
        assert_eq!(underflow.required_input_halo_pixels(), 0);
    }

    #[test]
    fn luma_key_error_display_names_the_invalid_parameter() {
        fn assert_error(error: &impl std::error::Error, needle: &str) {
            let message = error.to_string();
            assert!(
                message.contains(needle),
                "message {message:?} must name {needle}"
            );
        }
        let key_error = LumaKeyType::from_key("bogus").expect_err("unknown key");
        assert_eq!(key_error, LumaKeyError::KeyType("bogus".to_owned()));
        assert_error(&key_error, "key_type");
        assert_error(
            &error_of(LumaKeyType::Darker, -1.0, 0.0, 0.0),
            "threshold_levels",
        );
        assert_error(
            &error_of(LumaKeyType::Darker, 0.0, 300.0, 0.0),
            "tolerance_levels",
        );
        assert_error(&error_of(LumaKeyType::Darker, 0.0, 0.0, 9.0), "edge_thin");
    }

    // ── Luma level ──────────────────────────────────────────────────────────

    #[test]
    fn integer_code_levels_round_trip_exactly_in_f32() {
        for code in 0..=255_u16 {
            let level = f32::from(code) / 255.0;
            assert_eq!(
                (255.0 * level).to_bits(),
                f32::from(code).to_bits(),
                "code {code} must be exact in code levels"
            );
        }
    }

    #[test]
    fn level_uses_rec709_weights_with_clamping() {
        assert_eq!(level([0.0, 0.0, 0.0]).to_bits(), 0);
        assert_eq!(level([-0.0, -0.0, -0.0]).to_bits(), 0);
        assert_eq!(level([1.0, 1.0, 1.0]), 1.0);
        assert_eq!(level([1.0, 0.0, 0.0]), 0.2126_f32);
        assert_eq!(level([0.0, 1.0, 0.0]), 0.7152_f32);
        assert_eq!(level([0.0, 0.0, 1.0]), 0.0722_f32);
        assert!(
            level([0.0, 1.0, 0.0]) > level([1.0, 0.0, 0.0]),
            "green contributes more than red"
        );
        assert!(
            level([1.0, 0.0, 0.0]) > level([0.0, 0.0, 1.0]),
            "red contributes more than blue"
        );
        let mixed = [0.2_f32, 0.4, 0.6];
        let expected = 0.2126_f32 * mixed[0] + 0.7152_f32 * mixed[1] + 0.0722_f32 * mixed[2];
        assert_eq!(level(mixed), expected);
        assert_eq!(LumaKeyMattePrepared::level(mixed), expected);
        let reference = (0.2126_f64 * 0.2 + 0.7152_f64 * 0.4 + 0.0722_f64 * 0.6) as f32;
        assert_close(level(mixed), reference, "mixed color Rec.709 reference");

        // HDR above one and negative excursions clamp to the endpoints.
        assert_eq!(level([2.0, 2.0, 2.0]), 1.0);
        assert_eq!(level([4.0, 1.0, 1.0]), 1.0);
        assert_eq!(level([1.0, 2.0, 0.0]), 1.0);
        assert_eq!(level([-1.0, 0.0, 0.0]).to_bits(), 0);
        assert_eq!(level([-0.5, 0.0, 0.0]).to_bits(), 0);
        assert_eq!(level([-1.0, 0.2, 0.0]).to_bits(), 0);
        assert_eq!(level([f32::INFINITY, 0.0, 0.0]), 1.0);
        assert_eq!(level([f32::NEG_INFINITY, 0.0, 0.0]).to_bits(), 0);
        assert!(level([f32::NAN, 0.0, 0.0]).is_nan());
        assert!(level([f32::NAN, f32::NAN, f32::NAN]).is_nan());
    }

    #[test]
    fn neutral_gray_level_matches_the_weights_and_the_255_scale() {
        for code in [0.0_f32, 0.1, 0.25, 0.5, 0.7, 0.9, 1.0] {
            let actual = level([code; 3]);
            let reference = (0.2126_f64 * f64::from(code)
                + 0.7152_f64 * f64::from(code)
                + 0.0722_f64 * f64::from(code))
            .clamp(0.0, 1.0) as f32;
            assert_close(actual, reference, "neutral gray weight reference");
            assert_close(actual, code, "weights sum to one within f32 rounding");
            assert!(
                (255.0 * actual - 255.0 * code).abs() <= 5.0e-5,
                "code {code}: 255 * Y must track the code within f32 rounding"
            );
        }
        for code in 0..=255_u16 {
            let actual = level([f32::from(code) / 255.0; 3]);
            let normalized = f32::from(code) / 255.0;
            let reference = (0.2126_f64 * f64::from(normalized)
                + 0.7152_f64 * f64::from(normalized)
                + 0.0722_f64 * f64::from(normalized))
            .clamp(0.0, 1.0) as f32;
            assert!(
                (actual - reference).abs() <= 2.0e-7,
                "code {code}: expected {reference}, got {actual}"
            );
            assert!(
                (255.0 * actual - 255.0 * f32::from(code) / 255.0).abs() <= 5.0e-5,
                "code {code}: 255 * Y must track the code within f32 rounding"
            );
        }
    }

    // ── Polarity and tolerance boundaries ───────────────────────────────────

    #[test]
    fn keep_raw_boundaries_for_all_four_types_at_threshold_100_tolerance_20() {
        let threshold = 100.0;
        let tolerance = 20.0;
        let at = |key_type: LumaKeyType, tolerance: f64, code: f32| {
            make_prepared(key_type, threshold, tolerance, 0.0).keep_raw(code_level(code))
        };

        // Brighter: retain L <= 100 (equality retained); values above are keyed.
        assert!(at(LumaKeyType::Brighter, tolerance, 0.0));
        assert!(at(LumaKeyType::Brighter, tolerance, 60.0));
        assert!(at(LumaKeyType::Brighter, tolerance, 100.0));
        assert!(!at(LumaKeyType::Brighter, tolerance, 100.5));
        assert!(!at(LumaKeyType::Brighter, tolerance, 101.0));
        assert!(!at(LumaKeyType::Brighter, tolerance, 255.0));

        // Darker: retain L >= 100 (equality retained).
        assert!(!at(LumaKeyType::Darker, tolerance, 0.0));
        assert!(!at(LumaKeyType::Darker, tolerance, 60.0));
        assert!(!at(LumaKeyType::Darker, tolerance, 99.0));
        assert!(at(LumaKeyType::Darker, tolerance, 100.0));
        assert!(at(LumaKeyType::Darker, tolerance, 140.0));
        assert!(at(LumaKeyType::Darker, tolerance, 255.0));

        // Similar: key the inclusive band |L - 100| <= 20; retain just outside.
        assert!(at(LumaKeyType::Similar, tolerance, 0.0));
        assert!(at(LumaKeyType::Similar, tolerance, 79.0));
        assert!(!at(LumaKeyType::Similar, tolerance, 80.0));
        assert!(!at(LumaKeyType::Similar, tolerance, 100.0));
        assert!(!at(LumaKeyType::Similar, tolerance, 120.0));
        assert!(at(LumaKeyType::Similar, tolerance, 121.0));
        assert!(at(LumaKeyType::Similar, tolerance, 140.0));
        assert!(at(LumaKeyType::Similar, tolerance, 255.0));

        // Dissimilar: retain the inclusive band; key everything outside it.
        assert!(!at(LumaKeyType::Dissimilar, tolerance, 0.0));
        assert!(!at(LumaKeyType::Dissimilar, tolerance, 79.0));
        assert!(at(LumaKeyType::Dissimilar, tolerance, 80.0));
        assert!(at(LumaKeyType::Dissimilar, tolerance, 100.0));
        assert!(at(LumaKeyType::Dissimilar, tolerance, 120.0));
        assert!(!at(LumaKeyType::Dissimilar, tolerance, 121.0));
        assert!(!at(LumaKeyType::Dissimilar, tolerance, 140.0));
        assert!(!at(LumaKeyType::Dissimilar, tolerance, 255.0));

        // Tolerance zero: only exact equality is in the band.
        for code in [0.0_f32, 99.0, 100.0, 101.0, 255.0] {
            assert_eq!(
                at(LumaKeyType::Similar, 0.0, code),
                code != 100.0,
                "similar tol=0 at code {code}"
            );
            assert_eq!(
                at(LumaKeyType::Dissimilar, 0.0, code),
                code == 100.0,
                "dissimilar tol=0 at code {code}"
            );
        }

        // Fractional tolerance boundary: 100 +/- 0.5 is inside the inclusive band.
        for code in [99.5_f32, 100.5] {
            assert_eq!(
                code_level(code) * 255.0,
                code,
                "fractional boundary code {code} must be exact"
            );
            assert!(!at(LumaKeyType::Similar, 0.5, code));
            assert!(at(LumaKeyType::Dissimilar, 0.5, code));
        }
        assert!(at(LumaKeyType::Similar, 0.5, 99.4));
        assert!(at(LumaKeyType::Similar, 0.5, 100.6));
        assert!(!at(LumaKeyType::Dissimilar, 0.5, 99.4));
        assert!(!at(LumaKeyType::Dissimilar, 0.5, 100.6));
    }

    #[test]
    fn keep_raw_edges_at_threshold_zero_and_255() {
        let codes = [0.0_f32, 1.0, 128.0, 254.0, 255.0];
        let probe = |key_type: LumaKeyType, threshold: f64, tolerance: f64| -> Vec<bool> {
            codes
                .iter()
                .map(|&code| {
                    make_prepared(key_type, threshold, tolerance, 0.0).keep_raw(code_level(code))
                })
                .collect()
        };
        assert_eq!(
            probe(LumaKeyType::Brighter, 0.0, 0.0),
            vec![true, false, false, false, false]
        );
        assert_eq!(
            probe(LumaKeyType::Darker, 0.0, 0.0),
            vec![true, true, true, true, true]
        );
        assert_eq!(
            probe(LumaKeyType::Similar, 0.0, 0.0),
            vec![false, true, true, true, true]
        );
        assert_eq!(
            probe(LumaKeyType::Dissimilar, 0.0, 0.0),
            vec![true, false, false, false, false]
        );
        assert_eq!(
            probe(LumaKeyType::Brighter, 255.0, 0.0),
            vec![true, true, true, true, true]
        );
        assert_eq!(
            probe(LumaKeyType::Darker, 255.0, 0.0),
            vec![false, false, false, false, true]
        );
        assert_eq!(
            probe(LumaKeyType::Similar, 255.0, 0.0),
            vec![true, true, true, true, false]
        );
        assert_eq!(
            probe(LumaKeyType::Dissimilar, 255.0, 0.0),
            vec![false, false, false, false, true]
        );
    }

    #[test]
    fn tolerance_is_ignored_by_directional_predicates_but_not_by_fingerprint() {
        for key_type in [LumaKeyType::Brighter, LumaKeyType::Darker] {
            let baseline: Vec<bool> = (0..=255_u16)
                .map(|code| {
                    make_prepared(key_type, 100.0, 0.0, 0.0).keep_raw(f32::from(code) / 255.0)
                })
                .collect();
            for tolerance in [0.5_f64, 20.0, 100.0, 255.0] {
                let candidate = make_prepared(key_type, 100.0, tolerance, 0.0);
                let values: Vec<bool> =
                    (0..=255_u16).map(|code| candidate.keep_raw(f32::from(code) / 255.0)).collect();
                assert_eq!(
                    values, baseline,
                    "{key_type:?} must ignore tolerance {tolerance}"
                );
                assert_eq!(candidate.tolerance_level(), tolerance as f32);
                assert_ne!(
                    candidate.semantic_fingerprint(),
                    make_prepared(key_type, 100.0, 0.0, 0.0).semantic_fingerprint(),
                    "{key_type:?} tolerance {tolerance} must still change the fingerprint"
                );
            }
        }
        // Similar/dissimilar do use tolerance; show a concrete divergence.
        let loose = make_prepared(LumaKeyType::Similar, 100.0, 20.0, 0.0);
        let tight = make_prepared(LumaKeyType::Similar, 100.0, 10.0, 0.0);
        assert!(!loose.keep_raw(code_level(85.0)));
        assert!(tight.keep_raw(code_level(85.0)));
        let loose = make_prepared(LumaKeyType::Dissimilar, 100.0, 20.0, 0.0);
        let tight = make_prepared(LumaKeyType::Dissimilar, 100.0, 10.0, 0.0);
        assert!(loose.keep_raw(code_level(85.0)));
        assert!(!tight.keep_raw(code_level(85.0)));
    }

    #[test]
    fn wide_and_asymmetric_tolerance_bands_use_absolute_code_difference() {
        let keep = |key_type: LumaKeyType, threshold: f64, tolerance: f64, code: f32| {
            make_prepared(key_type, threshold, tolerance, 0.0).keep_raw(code_level(code))
        };
        // tol=255: every clamped level is inside the band, including T=0/255.
        for threshold in [0.0_f64, 100.0, 255.0] {
            for code in 0..=255_u16 {
                let code = f32::from(code);
                assert!(
                    !keep(LumaKeyType::Similar, threshold, 255.0, code),
                    "similar T={threshold} code={code} must be inside the full band"
                );
                assert!(
                    keep(LumaKeyType::Dissimilar, threshold, 255.0, code),
                    "dissimilar T={threshold} code={code} must retain inside the full band"
                );
            }
        }
        // T=50, tol=100: band is L in [-50, 150]; clamped levels 0..=150 inside.
        for code in [0.0_f32, 1.0, 49.0, 50.0, 51.0, 100.0, 149.0, 150.0] {
            assert!(
                !keep(LumaKeyType::Similar, 50.0, 100.0, code),
                "inside band code {code}"
            );
            assert!(
                keep(LumaKeyType::Dissimilar, 50.0, 100.0, code),
                "inside band code {code}"
            );
        }
        for code in [151.0_f32, 200.0, 254.0, 255.0] {
            assert!(
                keep(LumaKeyType::Similar, 50.0, 100.0, code),
                "outside band code {code}"
            );
            assert!(
                !keep(LumaKeyType::Dissimilar, 50.0, 100.0, code),
                "outside band code {code}"
            );
        }
        // T=10, tol=100: band is L in [-90, 110]; outside is 111..=255.
        for code in 0..=110_u16 {
            let code = f32::from(code);
            assert!(
                !keep(LumaKeyType::Similar, 10.0, 100.0, code),
                "inside code {code}"
            );
            assert!(
                keep(LumaKeyType::Dissimilar, 10.0, 100.0, code),
                "inside code {code}"
            );
        }
        for code in 111..=255_u16 {
            let code = f32::from(code);
            assert!(
                keep(LumaKeyType::Similar, 10.0, 100.0, code),
                "outside code {code}"
            );
            assert!(
                !keep(LumaKeyType::Dissimilar, 10.0, 100.0, code),
                "outside code {code}"
            );
        }
    }

    #[test]
    fn four_key_types_render_expected_mattes_on_neutral_grays() {
        let codes = [0.0_f32, 60.0, 79.0, 80.0, 100.0, 120.0, 121.0, 140.0, 255.0];
        let source: Vec<[f32; 4]> = codes.iter().map(|&code| neutral(code, 1.0)).collect();
        let width = codes.len();
        let cases: [(LumaKeyType, [bool; 9]); 4] = [
            (
                LumaKeyType::Brighter,
                [true, true, true, true, true, false, false, false, false],
            ),
            (
                LumaKeyType::Darker,
                [false, false, false, false, true, true, true, true, true],
            ),
            (
                LumaKeyType::Similar,
                [true, true, true, false, false, false, true, true, true],
            ),
            (
                LumaKeyType::Dissimilar,
                [false, false, false, true, true, true, false, false, false],
            ),
        ];
        for (key_type, expected) in cases {
            let pixels = run_key(&source, width, 1, key_type, 100.0, 20.0, 0.0);
            assert_matte(&pixels, &expected, key_type.key());
        }
        // Tolerance is ignored end-to-end for the directional types.
        for key_type in [LumaKeyType::Brighter, LumaKeyType::Darker] {
            let neutral_tolerance = run_key(&source, width, 1, key_type, 100.0, 0.0, 0.0);
            let wide_tolerance = run_key(&source, width, 1, key_type, 100.0, 255.0, 0.0);
            assert_eq!(
                neutral_tolerance, wide_tolerance,
                "{key_type:?} tolerance must not change rendered coverage"
            );
        }
        // T=100/tol=0: similar keys only equality; dissimilar retains only equality.
        let equality_codes = [0.0_f32, 99.0, 100.0, 101.0, 255.0];
        let equality_source: Vec<[f32; 4]> =
            equality_codes.iter().map(|&code| neutral(code, 1.0)).collect();
        let similar = run_key(
            &equality_source,
            equality_codes.len(),
            1,
            LumaKeyType::Similar,
            100.0,
            0.0,
            0.0,
        );
        assert_matte(
            &similar,
            &[true, true, false, true, true],
            "similar tol=0 frame",
        );
        let dissimilar = run_key(
            &equality_source,
            equality_codes.len(),
            1,
            LumaKeyType::Dissimilar,
            100.0,
            0.0,
            0.0,
        );
        assert_matte(
            &dissimilar,
            &[false, false, true, false, false],
            "dissimilar tol=0 frame",
        );
        // tol=255: similar keys everything, dissimilar retains everything.
        let similar = run_key(
            &equality_source,
            equality_codes.len(),
            1,
            LumaKeyType::Similar,
            100.0,
            255.0,
            0.0,
        );
        assert_matte(&similar, &[false; 5], "similar tol=255 frame");
        let dissimilar = run_key(
            &equality_source,
            equality_codes.len(),
            1,
            LumaKeyType::Dissimilar,
            100.0,
            255.0,
            0.0,
        );
        assert_matte(&dissimilar, &[true; 5], "dissimilar tol=255 frame");
        // The four types produce pairwise distinct patterns on the same frame.
        let patterns: Vec<Vec<bool>> = cases.iter().map(|(_, pattern)| pattern.to_vec()).collect();
        for first in 0..patterns.len() {
            for second in (first + 1)..patterns.len() {
                assert_ne!(
                    patterns[first], patterns[second],
                    "types {first} and {second} must not be invert aliases"
                );
            }
        }
    }

    #[test]
    fn frame_mattes_at_zero_and_255_threshold_edges() {
        let codes = [0.0_f32, 1.0, 128.0, 254.0, 255.0];
        let source: Vec<[f32; 4]> = codes.iter().map(|&code| neutral(code, 1.0)).collect();
        let width = codes.len();
        let check = |key_type: LumaKeyType, threshold: f64, expected: [bool; 5]| {
            let pixels = run_key(&source, width, 1, key_type, threshold, 0.0, 0.0);
            assert_matte(
                &pixels,
                &expected,
                &format!("{} T={threshold}", key_type.key()),
            );
        };
        check(
            LumaKeyType::Brighter,
            0.0,
            [true, false, false, false, false],
        );
        check(LumaKeyType::Darker, 0.0, [true, true, true, true, true]);
        check(LumaKeyType::Similar, 0.0, [false, true, true, true, true]);
        check(
            LumaKeyType::Dissimilar,
            0.0,
            [true, false, false, false, false],
        );
        check(LumaKeyType::Brighter, 255.0, [true, true, true, true, true]);
        check(
            LumaKeyType::Darker,
            255.0,
            [false, false, false, false, true],
        );
        check(LumaKeyType::Similar, 255.0, [true, true, true, true, false]);
        check(
            LumaKeyType::Dissimilar,
            255.0,
            [false, false, false, false, true],
        );
        // T=0 darker with tolerance 0 or 255 is still identity for finite grays.
        let neutral_tolerance = run_key(&source, width, 1, LumaKeyType::Darker, 0.0, 0.0, 0.0);
        let wide_tolerance = run_key(&source, width, 1, LumaKeyType::Darker, 0.0, 255.0, 0.0);
        assert_eq!(neutral_tolerance, wide_tolerance);
        assert!(neutral_tolerance.iter().all(|pixel| pixel[3] == 1.0));
    }

    #[test]
    fn default_darker_at_zero_retains_every_finite_level() {
        let prepared = LumaKeyMattePrepared::default();
        assert_eq!(prepared, make_prepared(LumaKeyType::Darker, 0.0, 0.0, 0.0));
        assert_eq!(prepared.key_type(), LumaKeyType::Darker);
        for code in 0..=255_u16 {
            let level = f32::from(code) / 255.0;
            assert!(prepared.keep_raw(level), "default must retain code {code}");
        }
        assert!(prepared.keep_raw(1.0));
        assert!(
            !prepared.keep_raw(f32::NAN),
            "NaN is never retained, even by the default"
        );
        let source: Vec<[f32; 4]> =
            (0..=255_u16).map(|code| neutral(f32::from(code), 1.0)).collect();
        let pixels = run_key(&source, source.len(), 1, LumaKeyType::Darker, 0.0, 0.0, 0.0);
        assert!(pixels.iter().all(|pixel| pixel[3] == 1.0));
        assert_black_rgb(&pixels);
        // A zero-alpha sample still has no eligibility under the default.
        let mut holes = vec![white(); 3];
        holes[0][3] = 0.0;
        holes[1][3] = 0.5;
        run_in_place(&mut holes, 3, 1, &prepared);
        assert_eq!(holes[0], [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(holes[1], [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn nan_luma_is_never_retained() {
        for key_type in LumaKeyType::ALL {
            for (threshold, tolerance, thin) in
                [(0.0, 0.0, 0.0), (100.0, 20.0, 0.0), (255.0, 255.0, 1.0)]
            {
                let prepared = make_prepared(key_type, threshold, tolerance, thin);
                assert!(
                    !prepared.keep_raw(f32::NAN),
                    "{key_type:?} T={threshold} tol={tolerance} thin={thin}"
                );
            }
            // With a non-negative radius a P0 sample is always coverage 0, so
            // these assertions also prove the NaN samples are not eligible.
            let prepared = make_prepared(key_type, 100.0, 20.0, 1.0);
            let mut pixels = vec![
                [f32::NAN, 0.5, 0.25, 1.0],
                [0.5, f32::NAN, 0.25, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ];
            run_in_place(&mut pixels, 3, 1, &prepared);
            assert_black_rgb(&pixels);
            assert_eq!(
                pixels[0],
                [0.0, 0.0, 0.0, 0.0],
                "{key_type:?} NaN red must be keyed"
            );
            assert_eq!(
                pixels[1],
                [0.0, 0.0, 0.0, 0.0],
                "{key_type:?} NaN green must be keyed"
            );
            assert!(
                (0.0..=1.0).contains(&pixels[2][3]),
                "{key_type:?} finite pixel coverage must stay normalized"
            );
        }
    }

    // ── Semantic fingerprint ────────────────────────────────────────────────

    #[test]
    fn fingerprint_matches_explicit_fnv1a_reference_and_pins_values() {
        let default = LumaKeyMattePrepared::default();
        assert_eq!(default.semantic_fingerprint(), 0x1968_785f_975d_3a5b);
        assert_eq!(
            default.semantic_fingerprint(),
            fingerprint_reference(LumaKeyType::Darker, 0.0, 0.0, 0.0)
        );
        let cases: [(LumaKeyType, f64, f64, f64, u64); 4] = [
            (LumaKeyType::Darker, 100.0, 20.0, 1.4, 0x6173_be6d_ae3c_378e),
            (
                LumaKeyType::Brighter,
                255.0,
                255.0,
                -5.0,
                0x5382_6eb4_f9b2_3dea,
            ),
            (
                LumaKeyType::Similar,
                100.0,
                20.0,
                0.5,
                0x3aac_8f2a_101f_da14,
            ),
            (
                LumaKeyType::Dissimilar,
                127.9,
                20.0,
                -4.9,
                0xd238_e9c6_e0c4_6c33,
            ),
        ];
        for (key_type, threshold, tolerance, thin, pinned) in cases {
            let prepared = make_prepared(key_type, threshold, tolerance, thin);
            assert_eq!(
                prepared.semantic_fingerprint(),
                fingerprint_reference(
                    key_type,
                    prepared.threshold_level(),
                    prepared.tolerance_level(),
                    prepared.thin_pixels(),
                ),
                "{key_type:?} {threshold}/{tolerance}/{thin} reference"
            );
            assert_eq!(
                prepared.semantic_fingerprint(),
                pinned,
                "{key_type:?} {threshold}/{tolerance}/{thin} pinned"
            );
            let rebuilt = make_prepared(key_type, threshold, tolerance, thin);
            assert_eq!(
                prepared.semantic_fingerprint(),
                rebuilt.semantic_fingerprint(),
                "fingerprint is deterministic"
            );
        }
    }

    #[test]
    fn fingerprint_changes_for_every_field_and_type() {
        let base = make_prepared(LumaKeyType::Darker, 100.0, 20.0, 1.4);
        let baseline = base.semantic_fingerprint();
        let variants = [
            (
                "threshold",
                make_prepared(LumaKeyType::Darker, 100.5, 20.0, 1.4),
            ),
            (
                "tolerance",
                make_prepared(LumaKeyType::Darker, 100.0, 21.0, 1.4),
            ),
            ("thin", make_prepared(LumaKeyType::Darker, 100.0, 20.0, 1.5)),
            (
                "type",
                make_prepared(LumaKeyType::Brighter, 100.0, 20.0, 1.4),
            ),
        ];
        for (name, variant) in variants {
            assert_ne!(
                variant.semantic_fingerprint(),
                baseline,
                "{name} must change the fingerprint"
            );
        }
        let type_hashes: std::collections::BTreeSet<u64> = LumaKeyType::ALL
            .iter()
            .map(|&key_type| make_prepared(key_type, 100.0, 20.0, 1.4).semantic_fingerprint())
            .collect();
        assert_eq!(type_hashes.len(), 4, "all four semantic types must differ");
        // Tolerance is part of identity for every type, including the
        // directional ones whose predicate it cannot change.
        for key_type in LumaKeyType::ALL {
            let mut hashes = std::collections::BTreeSet::new();
            for (threshold, tolerance, thin) in [
                (100.0, 20.0, 1.4),
                (100.0, 21.0, 1.4),
                (101.0, 20.0, 1.4),
                (100.0, 20.0, 1.5),
                (100.0, 20.0, -1.4),
            ] {
                assert!(
                    hashes.insert(
                        make_prepared(key_type, threshold, tolerance, thin).semantic_fingerprint()
                    ),
                    "field change collided for {key_type:?}"
                );
            }
        }
        // The domain and semantic discriminant participate: field-only FNV
        // cannot collide with the domain-separated value.
        let fields_only = fnv1a_reference(&[
            &base.threshold_level().to_bits().to_le_bytes(),
            &base.tolerance_level().to_bits().to_le_bytes(),
            &base.thin_pixels().to_bits().to_le_bytes(),
        ]);
        assert_ne!(baseline, fields_only);
        assert_eq!(
            baseline,
            fingerprint_reference(
                base.key_type(),
                base.threshold_level(),
                base.tolerance_level(),
                base.thin_pixels()
            )
        );
    }

    #[test]
    fn fingerprint_uses_canonical_zero_bits() {
        let positive = make_prepared(LumaKeyType::Brighter, 0.0, 0.0, 0.0);
        let negative = make_prepared(LumaKeyType::Brighter, -0.0, -0.0, -0.0);
        assert_eq!(negative.threshold_level().to_bits(), 0);
        assert_eq!(negative.tolerance_level().to_bits(), 0);
        assert_eq!(negative.thin_pixels().to_bits(), 0);
        assert_eq!(
            positive.semantic_fingerprint(),
            negative.semantic_fingerprint()
        );
        let tiny = make_prepared(LumaKeyType::Brighter, 1.0e-300, 0.0, -1.0e-300);
        assert_eq!(tiny.semantic_fingerprint(), positive.semantic_fingerprint());
        assert_eq!(
            positive.semantic_fingerprint(),
            fingerprint_reference(LumaKeyType::Brighter, 0.0, 0.0, 0.0)
        );
        // Canonical zero differs from any nonzero control.
        let nonzero = make_prepared(LumaKeyType::Brighter, 0.0, 0.0, 0.1);
        assert_ne!(
            positive.semantic_fingerprint(),
            nonzero.semantic_fingerprint()
        );
        assert_ne!(
            negative.semantic_fingerprint(),
            nonzero.semantic_fingerprint()
        );
        assert_eq!(nonzero.required_input_halo_pixels(), 1);
    }

    // ── Halo bound ──────────────────────────────────────────────────────────

    #[test]
    fn required_halo_follows_the_signed_thin_radius() {
        let cases = [
            (0.0_f64, 0_u32),
            (-0.0, 0),
            (1.0e-9, 1),
            (0.1, 1),
            (0.5, 1),
            (0.999, 1),
            (1.0, 2),
            (1.4, 2),
            (1.999, 2),
            (2.0, 3),
            (4.0, 5),
            (4.9, 5),
            (4.999, 5),
            (5.0, 6),
            (-1.0e-9, 1),
            (-0.1, 1),
            (-0.5, 1),
            (-1.0, 2),
            (-1.4, 2),
            (-2.0, 3),
            (-4.9, 5),
            (-5.0, 6),
        ];
        for (thin, expected) in cases {
            let prepared = make_prepared(LumaKeyType::Darker, 0.0, 0.0, thin);
            assert_eq!(
                prepared.required_input_halo_pixels(),
                expected,
                "thin {thin}"
            );
            assert!(
                prepared.required_input_halo_pixels() <= 6,
                "halo is at most six for the hard range"
            );
        }
    }

    // ── Signed-distance thinning ────────────────────────────────────────────

    #[test]
    fn thin_zero_is_the_exact_binary_predicate_without_blur() {
        let width = 23;
        let height = 19;
        let source = rich_source(width, height);
        let prepared = pair_matte(0.0);
        let predicate_bits = oracle_predicate(&source, &prepared);
        assert!(
            predicate_bits.contains(&1),
            "fixture must contain retained samples"
        );
        assert!(
            predicate_bits.contains(&0),
            "fixture must contain keyed samples"
        );
        assert_eq!(prepared.required_input_halo_pixels(), 0);

        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        let expected: Vec<f32> = predicate_bits.iter().map(|&bit| f32::from(bit)).collect();
        assert_matte_bits(&pixels, &expected, "S=0 full frame");

        let full = run_roi(
            &source,
            width,
            height,
            EffectPixelRoi::new(0, 0, width as u32, height as u32),
            &prepared,
        );
        assert_eq!(full, expected);
        for (index, &bit) in predicate_bits.iter().enumerate() {
            let x = index % width;
            let y = index / width;
            let tile = run_roi(
                &source,
                width,
                height,
                EffectPixelRoi::new(x as u32, y as u32, 1, 1),
                &prepared,
            );
            assert_eq!(tile, vec![f32::from(bit)], "S=0 1x1 tile at ({x},{y})");
        }
    }

    #[test]
    fn signed_thin_integer_steps_erode_and_dilate_the_retained_step() {
        let width = 24;
        let height = 3;
        let start = 7;
        let source = stripe_source(width, height, start);
        let run = |thin: f32| {
            let prepared = pair_matte(thin);
            let mut pixels = source.clone();
            run_in_place(&mut pixels, width, height, &prepared);
            pixels
        };

        // +1 removes only the boundary sample (D = 1).
        let eroded_one = run(1.0);
        assert_black_rgb(&eroded_one);
        for y in 0..height {
            assert_eq!(
                alpha_at(&eroded_one, width, 6, y),
                0.0,
                "S=+1 keyed side stays keyed"
            );
            assert_eq!(alpha_at(&eroded_one, width, 7, y), 0.0, "S=+1 removes D=1");
            assert_eq!(alpha_at(&eroded_one, width, 8, y), 1.0, "S=+1 keeps D=2");
            assert_eq!(
                alpha_at(&eroded_one, width, 23, y),
                1.0,
                "S=+1 keeps the interior"
            );
        }

        // +2 removes D=1 and D=2; D=3 survives.
        let eroded_two = run(2.0);
        for y in 0..height {
            assert_eq!(alpha_at(&eroded_two, width, 6, y), 0.0);
            assert_eq!(alpha_at(&eroded_two, width, 7, y), 0.0, "S=+2 removes D=1");
            assert_eq!(alpha_at(&eroded_two, width, 8, y), 0.0, "S=+2 removes D=2");
            assert_eq!(alpha_at(&eroded_two, width, 9, y), 1.0, "S=+2 keeps D=3");
        }

        // +5 removes exactly the five-pixel inward rind D = 1..=5.
        let eroded_five = run(5.0);
        for y in 0..height {
            for x in 0..=6 {
                assert_eq!(
                    alpha_at(&eroded_five, width, x, y),
                    0.0,
                    "S=+5 keyed side x={x}"
                );
            }
            for x in 7..=11 {
                assert_eq!(
                    alpha_at(&eroded_five, width, x, y),
                    0.0,
                    "S=+5 removes rind D={} at x={x}",
                    x - start + 1
                );
            }
            for x in 12..width {
                assert_eq!(
                    alpha_at(&eroded_five, width, x, y),
                    1.0,
                    "S=+5 keeps D>5 at x={x}"
                );
            }
        }

        // -1 fills only the adjacent keyed sample x=6 (D = 1).
        let dilated_one = run(-1.0);
        assert_black_rgb(&dilated_one);
        for y in 0..height {
            assert_eq!(alpha_at(&dilated_one, width, 6, y), 1.0, "S=-1 fills D=1");
            assert_eq!(
                alpha_at(&dilated_one, width, 5, y),
                0.0,
                "S=-1 leaves D=2 keyed"
            );
            assert_eq!(
                alpha_at(&dilated_one, width, 7, y),
                1.0,
                "S=-1 keeps the retained side"
            );
            assert_eq!(alpha_at(&dilated_one, width, 0, y), 0.0);
        }

        // -2 fills D=1 and D=2; D=3 remains keyed.
        let dilated_two = run(-2.0);
        for y in 0..height {
            assert_eq!(alpha_at(&dilated_two, width, 6, y), 1.0);
            assert_eq!(alpha_at(&dilated_two, width, 5, y), 1.0, "S=-2 fills D=2");
            assert_eq!(
                alpha_at(&dilated_two, width, 4, y),
                0.0,
                "S=-2 leaves D=3 keyed"
            );
            assert_eq!(alpha_at(&dilated_two, width, 7, y), 1.0);
        }

        // -5 fills five outside samples x=2..=6; x=1 (D = 6) stays keyed.
        let dilated_five = run(-5.0);
        for y in 0..height {
            for x in 2..=6 {
                assert_eq!(
                    alpha_at(&dilated_five, width, x, y),
                    1.0,
                    "S=-5 fills D<=5 at x={x}"
                );
            }
            assert_eq!(
                alpha_at(&dilated_five, width, 1, y),
                0.0,
                "S=-5 leaves D=6 keyed"
            );
            assert_eq!(
                alpha_at(&dilated_five, width, 0, y),
                0.0,
                "S=-5 leaves far keyed samples keyed"
            );
            for x in 7..width {
                assert_eq!(
                    alpha_at(&dilated_five, width, x, y),
                    1.0,
                    "S=-5 keeps retained x={x}"
                );
            }
        }
    }

    #[test]
    fn fractional_thin_produces_signed_subpixel_ramps() {
        let width = 16;
        let height = 3;
        let start = 4;
        let source = stripe_source(width, height, start);
        let coverage = |thin: f32, x: usize| {
            let prepared = pair_matte(thin);
            let mut pixels = source.clone();
            run_in_place(&mut pixels, width, height, &prepared);
            assert_black_rgb(&pixels);
            alpha_at(&pixels, width, x, 0)
        };

        // Positive fractions: the innermost retained sample D=1 is partial.
        assert_close(coverage(0.5, 4), 0.5, "S=+0.5, D=1");
        assert_close(coverage(0.5, 5), 1.0, "S=+0.5, D=2");
        assert_close(coverage(0.5, 3), 0.0, "S=+0.5 keyed neighbour");
        assert_close(coverage(0.3, 4), 0.7, "S=+0.3, D=1");
        assert_close(coverage(0.3, 5), 1.0, "S=+0.3, D=2");
        assert_close(coverage(0.1, 4), 0.9, "S=+0.1, D=1");
        assert_close(coverage(0.1, 5), 1.0, "S=+0.1, D=2");

        // Negative fractions: the adjacent keyed sample D=1 receives the ramp.
        assert_close(coverage(-0.5, 3), 0.5, "S=-0.5, D=1");
        assert_close(coverage(-0.5, 2), 0.0, "S=-0.5, D=2");
        assert_close(coverage(-0.5, 4), 1.0, "S=-0.5 retained");
        assert_close(coverage(-0.3, 3), 0.3, "S=-0.3, D=1");
        assert_close(coverage(-0.3, 2), 0.0, "S=-0.3, D=2");
        assert_close(coverage(-0.1, 3), 0.1, "S=-0.1, D=1");
        assert_close(coverage(-0.1, 2), 0.0, "S=-0.1, D=2");

        // +1.4 removes D=1, gives 0.6 at D=2, and saturates at D=3.
        assert_close(coverage(1.4, 4), 0.0, "S=+1.4, D=1");
        assert_close(coverage(1.4, 5), 0.6, "S=+1.4, D=2");
        assert_close(coverage(1.4, 6), 1.0, "S=+1.4, D=3");
        // -1.4 saturates D=1, gives 0.4 at D=2, and is zero at D=3.
        assert_close(coverage(-1.4, 3), 1.0, "S=-1.4, D=1");
        assert_close(coverage(-1.4, 2), 0.4, "S=-1.4, D=2");
        assert_close(coverage(-1.4, 1), 0.0, "S=-1.4, D=3");
        assert_close(coverage(-1.4, 4), 1.0, "S=-1.4 retained");

        // Zero radius is exact binary, never a half-covered boundary.
        for x in 0..width {
            let expected: f32 = if x >= start { 1.0 } else { 0.0 };
            assert_eq!(
                coverage(0.0, x).to_bits(),
                expected.to_bits(),
                "S=0 exact at x={x}"
            );
        }
    }

    #[test]
    fn signed_thin_uses_euclidean_distance_not_manhattan() {
        let width = 9;
        let height = 9;

        // Positive radius: all retained except one keyed sample at (6, 4).
        let mut keyed_witness = vec![white(); width * height];
        keyed_witness[4 * width + 6] = black();
        let prepared = pair_matte(1.4);
        let mut pixels = keyed_witness.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        assert_close(alpha_at(&pixels, width, 5, 4), 0.0, "S=+1.4, D=1");
        assert_close(
            alpha_at(&pixels, width, 5, 3),
            2.0_f32.sqrt() - 1.4,
            "S=+1.4, diagonal D=sqrt2",
        );
        assert_close(alpha_at(&pixels, width, 4, 4), 2.0 - 1.4, "S=+1.4, D=2");
        assert_close(
            alpha_at(&pixels, width, 4, 3),
            5.0_f32.sqrt() - 1.4,
            "S=+1.4, D=sqrt5",
        );
        assert_close(alpha_at(&pixels, width, 4, 2), 1.0, "S=+1.4, D=sqrt8");
        assert_close(alpha_at(&pixels, width, 3, 4), 1.0, "S=+1.4, D=3");

        // Negative radius: all keyed except one retained seed at (4, 4).
        let mut retained_seed = vec![black(); width * height];
        retained_seed[4 * width + 4] = white();
        let prepared = pair_matte(-1.4);
        let mut pixels = retained_seed;
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        assert_close(alpha_at(&pixels, width, 4, 4), 1.0, "seed retained");
        assert_close(alpha_at(&pixels, width, 5, 4), 1.0, "S=-1.4, D=1 saturates");
        assert_close(
            alpha_at(&pixels, width, 5, 5),
            1.0 - 2.0_f32.sqrt() + 1.4,
            "S=-1.4, diagonal D=sqrt2",
        );
        assert_close(
            alpha_at(&pixels, width, 6, 4),
            0.4,
            "S=-1.4, orthogonal D=2",
        );
        assert_close(
            alpha_at(&pixels, width, 6, 5),
            1.0 - 5.0_f32.sqrt() + 1.4,
            "S=-1.4, D=sqrt5",
        );
        assert_close(
            alpha_at(&pixels, width, 6, 6),
            0.0,
            "S=-1.4, D=sqrt8 clamps to zero",
        );
        assert_close(
            alpha_at(&pixels, width, 7, 4),
            0.0,
            "S=-1.4, D=3 clamps to zero",
        );
    }

    #[test]
    fn isolated_seed_and_one_pixel_line_follow_signed_distance() {
        // Isolated retained seed at (5, 5) in an 11x11 keyed field.
        let width = 11;
        let height = 11;
        let cx = 5;
        let cy = 5;
        let mut source = vec![black(); width * height];
        source[cy * width + cx] = white();
        let prepared = pair_matte(-1.0);
        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        let diagonal = 1.0 - 2.0_f32.sqrt() - (-1.0);
        for y in 0..height {
            for x in 0..width {
                let dx = (x as isize - cx as isize).unsigned_abs();
                let dy = (y as isize - cy as isize).unsigned_abs();
                let expected = if dx == 0 && dy == 0 {
                    1.0
                } else if dx * dx + dy * dy == 1 {
                    // D=1: 1 - 1 - (-1) = 1.
                    1.0
                } else if dx == 1 && dy == 1 {
                    diagonal
                } else {
                    // D=2 gives 0; D=sqrt5 and beyond clamp to 0. A Manhattan
                    // dilation would instead light up D=2 and zero the diagonal.
                    0.0
                };
                assert_close(
                    alpha_at(&pixels, width, x, y),
                    expected,
                    &format!("S=-1 circular fringe at ({x},{y})"),
                );
            }
        }
        assert_close(
            alpha_at(&pixels, width, cx + 1, cy + 1),
            2.0 - 2.0_f32.sqrt(),
            "diagonal D=sqrt2",
        );
        assert_eq!(
            alpha_at(&pixels, width, cx + 2, cy),
            0.0,
            "orthogonal D=2 is outside the S=-1 fringe"
        );

        // S=+0.5: only the isolated retained sample is half covered.
        let prepared = pair_matte(0.5);
        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        for y in 0..height {
            for x in 0..width {
                let expected = if x == cx && y == cy { 0.5 } else { 0.0 };
                assert_close(
                    alpha_at(&pixels, width, x, y),
                    expected,
                    &format!("S=+0.5 isolated seed at ({x},{y})"),
                );
            }
        }

        // S=+1: the isolated sample vanishes (D=1, S=1 => 0).
        let prepared = pair_matte(1.0);
        let mut pixels = source;
        run_in_place(&mut pixels, width, height, &prepared);
        assert!(
            pixels.iter().all(|pixel| pixel[3] == 0.0),
            "an isolated sample has no inradius and disappears at S>=1"
        );

        // A one-pixel-wide retained line also vanishes at S>=1.
        let width = 5;
        let height = 5;
        let mut line = vec![black(); width * height];
        for y in 0..height {
            line[y * width + 2] = white();
        }
        let prepared = pair_matte(1.0);
        let mut pixels = line.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert!(
            pixels.iter().all(|pixel| pixel[3] == 0.0),
            "a one-pixel line disappears at S=+1"
        );

        let prepared = pair_matte(0.5);
        let mut pixels = line.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        for y in 0..height {
            for x in 0..width {
                let expected = if x == 2 { 0.5 } else { 0.0 };
                assert_close(
                    alpha_at(&pixels, width, x, y),
                    expected,
                    &format!("S=+0.5 line at ({x},{y})"),
                );
            }
        }

        let prepared = pair_matte(-1.0);
        let mut pixels = line;
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        for y in 0..height {
            assert_eq!(alpha_at(&pixels, width, 2, y), 1.0, "S=-1 line centre");
            assert_eq!(alpha_at(&pixels, width, 1, y), 1.0, "S=-1 line D=1");
            assert_eq!(alpha_at(&pixels, width, 3, y), 1.0, "S=-1 line D=1");
            assert_eq!(alpha_at(&pixels, width, 0, y), 0.0, "S=-1 line D=2");
            assert_eq!(alpha_at(&pixels, width, 4, y), 0.0, "S=-1 line D=2");
        }
    }

    #[test]
    fn frames_without_opposite_samples_saturate_without_border_erosion() {
        let cases = [
            (white(), 5.0_f32, 1.0_f32),
            (white(), -5.0, 1.0),
            (white(), 1.4, 1.0),
            (black(), -5.0, 0.0),
            (black(), 5.0, 0.0),
            (black(), -1.4, 0.0),
        ];
        for (source_color, thin, expected) in cases {
            let source = vec![source_color; 9 * 7];
            let prepared = pair_matte(thin);
            let mut pixels = source;
            run_in_place(&mut pixels, 9, 7, &prepared);
            assert_black_rgb(&pixels);
            for (index, pixel) in pixels.iter().enumerate() {
                assert_eq!(
                    pixel[3].to_bits(),
                    expected.to_bits(),
                    "all-{} frame at S={thin}, pixel {index}",
                    if source_color[0] == 0.0 {
                        "keyed"
                    } else {
                        "retained"
                    }
                );
            }
        }
    }

    #[test]
    fn frame_exterior_is_absent_not_an_opposite_sample() {
        // A retained block touching the left frame border: x=0 has its only
        // opposite at x=3 (D=3), not at an imaginary x=-1 (D=1).
        let width = 8;
        let height = 3;
        let mut source = vec![black(); width * height];
        for y in 0..height {
            for x in 0..=2 {
                source[y * width + x] = white();
            }
        }
        let prepared = pair_matte(2.0);
        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        for y in 0..height {
            assert_eq!(
                alpha_at(&pixels, width, 0, y),
                1.0,
                "left-border retained sample has D=3"
            );
            assert_eq!(
                alpha_at(&pixels, width, 1, y),
                0.0,
                "D=2 is removed at S=+2"
            );
            assert_eq!(
                alpha_at(&pixels, width, 2, y),
                0.0,
                "D=1 is removed at S=+2"
            );
            assert_eq!(
                alpha_at(&pixels, width, 3, y),
                0.0,
                "keyed side stays transparent"
            );
        }

        // Mirrored block touching the right frame border.
        let mut source = vec![black(); width * height];
        for y in 0..height {
            for x in 5..width {
                source[y * width + x] = white();
            }
        }
        let mut pixels = source;
        run_in_place(&mut pixels, width, height, &prepared);
        for y in 0..height {
            assert_eq!(
                alpha_at(&pixels, width, 7, y),
                1.0,
                "right-border retained sample has D=3"
            );
            assert_eq!(alpha_at(&pixels, width, 6, y), 0.0, "D=2 is removed");
            assert_eq!(alpha_at(&pixels, width, 5, y), 0.0, "D=1 is removed");
            assert_eq!(alpha_at(&pixels, width, 4, y), 0.0);
        }

        // A seed in the top-left corner dilates only into the frame; the
        // absent exterior provides neither opposite samples nor extra coverage.
        let width = 7;
        let height = 7;
        let mut source = vec![black(); width * height];
        source[0] = white();
        let prepared = pair_matte(-1.0);
        let mut pixels = source;
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        assert_eq!(alpha_at(&pixels, width, 0, 0), 1.0, "corner seed retained");
        assert_eq!(alpha_at(&pixels, width, 1, 0), 1.0, "D=1 neighbour");
        assert_eq!(alpha_at(&pixels, width, 0, 1), 1.0, "D=1 neighbour");
        assert_close(
            alpha_at(&pixels, width, 1, 1),
            2.0 - 2.0_f32.sqrt(),
            "diagonal D=sqrt2",
        );
        assert_eq!(alpha_at(&pixels, width, 2, 0), 0.0, "D=2 is zero at S=-1");
        assert_eq!(alpha_at(&pixels, width, 6, 6), 0.0, "far corner stays zero");
    }

    #[test]
    fn equal_distance_ties_and_mirrored_patterns_are_scan_order_independent() {
        let width = 9;
        let height = 1;

        // A keyed target at x=4 has two retained seeds at equal distance D=2;
        // both together must give the same scalar as either one alone.
        let mut left_only = vec![black(); width];
        left_only[2] = white();
        let mut both = left_only.clone();
        both[6] = white();
        let mut right_only = vec![black(); width];
        right_only[6] = white();
        let prepared = pair_matte(-1.4);
        let mut outputs: Vec<Vec<[f32; 4]>> = Vec::new();
        for source in [&left_only, &both, &right_only] {
            let mut pixels = source.to_vec();
            run_in_place(&mut pixels, width, height, &prepared);
            assert_close(
                alpha_at(&pixels, width, 4, 0),
                0.4,
                "tied retained seeds at D=2, S=-1.4",
            );
            outputs.push(pixels);
        }
        for x in 0..width {
            assert_eq!(
                outputs[2][x][3].to_bits(),
                outputs[0][width - 1 - x][3].to_bits(),
                "left-only and right-only seeds mirror at x={x}"
            );
        }

        // A retained target at x=4 has two keyed witnesses at equal distance
        // D=2; both together match either one alone (coverage 2 - 1.4 = 0.6).
        let mut keyed_left = vec![white(); width];
        keyed_left[2] = black();
        let mut keyed_both = keyed_left.clone();
        keyed_both[6] = black();
        let mut keyed_right = vec![white(); width];
        keyed_right[6] = black();
        let prepared = pair_matte(1.4);
        for source in [&keyed_left, &keyed_both, &keyed_right] {
            let mut pixels = source.to_vec();
            run_in_place(&mut pixels, width, height, &prepared);
            assert_close(
                alpha_at(&pixels, width, 4, 0),
                0.6,
                "tied keyed witnesses at D=2, S=+1.4",
            );
        }

        // Whole rich frame: horizontal and vertical reflections give reflected
        // coverage bit for bit for every signed radius.
        let width = 23;
        let height = 19;
        let source = rich_source(width, height);
        for thin in [-5.0_f32, -4.9, -1.4, -0.3, 0.0, 0.3, 1.4, 4.9, 5.0] {
            let prepared = pair_matte(thin);
            let mut original = source.clone();
            run_in_place(&mut original, width, height, &prepared);
            let mut horizontal = horizontal_mirror(&source, width, height);
            run_in_place(&mut horizontal, width, height, &prepared);
            let mut vertical = vertical_mirror(&source, width, height);
            run_in_place(&mut vertical, width, height, &prepared);
            assert_black_rgb(&horizontal);
            assert_black_rgb(&vertical);
            for y in 0..height {
                for x in 0..width {
                    assert_eq!(
                        alpha_at(&horizontal, width, x, y).to_bits(),
                        alpha_at(&original, width, width - 1 - x, y).to_bits(),
                        "horizontal mirror S={thin} at ({x},{y})"
                    );
                    assert_eq!(
                        alpha_at(&vertical, width, x, y).to_bits(),
                        alpha_at(&original, width, x, height - 1 - y).to_bits(),
                        "vertical mirror S={thin} at ({x},{y})"
                    );
                }
            }
        }
    }

    // ── Kernel eligibility, alpha, and in-place semantics ───────────────────

    #[test]
    fn zero_alpha_holes_are_keyed_and_hidden_rgb_is_never_sampled() {
        let width = 9;
        let height = 7;
        let make_source = |hidden: [f32; 4]| -> Vec<[f32; 4]> {
            let mut source = vec![black(); width * height];
            for y in 0..height {
                for x in 0..width {
                    if (2..=6).contains(&x) && (1..=5).contains(&y) {
                        source[y * width + x] = white();
                    }
                }
            }
            // Alpha-zero holes: one inside the retained block, one adjacent on
            // the keyed side, and two farther out.
            for &(x, y) in &[(4usize, 3usize), (1, 1), (0, 3), (8, 6)] {
                source[y * width + x] = hidden;
            }
            // Negative-zero alpha is not positive coverage and carries hidden
            // negative-zero RGB.
            source[0] = [-0.0, -0.0, -0.0, -0.0];
            source
        };
        let bright = make_source([1.0, 1.0, 1.0, 0.0]);
        let colored = make_source([0.9, 0.4, 0.2, 0.0]);
        let dark = make_source([0.0, 0.0, 0.0, 0.0]);

        for thin in [-2.0_f32, -1.0, 0.0, 1.0, 2.0] {
            let prepared = pair_matte(thin);
            let expected = oracle_thin(&oracle_predicate(&bright, &prepared), width, height, thin);
            let mut pixels = bright.clone();
            run_in_place(&mut pixels, width, height, &prepared);
            assert_matte_bits(&pixels, &expected, &format!("alpha holes S={thin}"));

            // Hidden RGB (bright, coloured, or black) at alpha zero cannot
            // change eligibility, seeding, or the resulting matte.
            for frame in [&colored, &dark] {
                let mut other = frame.clone();
                run_in_place(&mut other, width, height, &prepared);
                assert_eq!(
                    other, pixels,
                    "hidden RGB must not affect alpha-zero samples at S={thin}"
                );
            }

            if thin == 0.0 {
                assert_eq!(alpha_at(&pixels, width, 4, 3), 0.0, "hole inside block");
                assert_eq!(alpha_at(&pixels, width, 1, 1), 0.0, "hole beside block");
                assert_eq!(alpha_at(&pixels, width, 0, 3), 0.0, "far hole");
                assert_eq!(
                    alpha_at(&pixels, width, 0, 0),
                    0.0,
                    "negative-zero alpha is ineligible"
                );
                assert_eq!(alpha_at(&pixels, width, 8, 6), 0.0, "corner hole");
                assert_eq!(
                    alpha_at(&pixels, width, 3, 3),
                    1.0,
                    "S=0 is exact: a retained neighbour of a hole stays fully covered"
                );
            }
            if thin == -1.0 {
                assert_eq!(
                    alpha_at(&pixels, width, 4, 3),
                    1.0,
                    "S=-1 dilation reaches the P0 hole inside the block"
                );
                assert_eq!(
                    alpha_at(&pixels, width, 1, 1),
                    1.0,
                    "S=-1 dilation reaches the D=1 hole beside the block"
                );
                assert_eq!(
                    alpha_at(&pixels, width, 0, 3),
                    0.0,
                    "S=-1 leaves the D=2 hole at zero"
                );
                assert_eq!(
                    alpha_at(&pixels, width, 8, 6),
                    0.0,
                    "S=-1 leaves the far hole at zero"
                );
            }
            if thin == -2.0 {
                assert_eq!(alpha_at(&pixels, width, 4, 3), 1.0);
                assert_eq!(alpha_at(&pixels, width, 0, 3), 1.0, "D=2 hole fills");
                assert_close(
                    alpha_at(&pixels, width, 8, 6),
                    1.0 - 5.0_f32.sqrt() + 2.0,
                    "corner hole D=sqrt5 at S=-2",
                );
                assert_close(
                    alpha_at(&pixels, width, 0, 0),
                    1.0 - 5.0_f32.sqrt() + 2.0,
                    "negative-zero hole D=sqrt5 at S=-2",
                );
            }
        }
    }

    #[test]
    fn straight_rgb_and_positive_alpha_drive_eligibility_only() {
        // Same straight gray at different alpha values classifies identically:
        // alpha does not premultiply or weight the luma.
        let source = vec![
            neutral(60.0, 1.0),
            neutral(60.0, 0.5),
            neutral(60.0, 0.25),
            neutral(140.0, 1.0),
            neutral(140.0, 0.5),
            neutral(140.0, 0.25),
        ];
        let pixels = run_key(&source, 6, 1, LumaKeyType::Darker, 100.0, 0.0, 0.0);
        assert_matte(
            &pixels,
            &[false, false, false, true, true, true],
            "gray luma ignores alpha for eligibility",
        );

        // Semi-transparent and tiny positive alpha are eligible; the matte is
        // Tthin, not source_alpha * Tthin (the graph mask multiplies once).
        let mut source = vec![
            [1.0, 1.0, 1.0, 0.25],
            [1.0, 1.0, 1.0, f32::MIN_POSITIVE],
            [1.0, 1.0, 1.0, 1.0 / 65_535.0],
            [0.0, 0.0, 0.0, 0.25],
            [1.0, 1.0, 1.0, 0.0],
            [1.0, 1.0, 1.0, -0.0],
            [1.0, 1.0, 1.0, -0.25],
        ];
        let prepared = pair_matte(0.0);
        let pixel_count = source.len();
        run_in_place(&mut source, pixel_count, 1, &prepared);
        assert_matte(
            &source,
            &[true, true, true, false, false, false, false],
            "positive alpha eligibility, threshold 128",
        );

        // Near a boundary at S=+0.5 the coverage depends on distance only; an
        // eligible alpha of 0.25 still receives the full 0.5 ramp.
        let mut step = vec![
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 0.25],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let prepared = pair_matte(0.5);
        run_in_place(&mut step, 5, 1, &prepared);
        assert_eq!(step[0], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(step[1], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(step[2], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            step[3],
            [0.0, 0.0, 0.0, 0.5],
            "matte is 0.5, not 0.25 * 0.5; the source alpha applies downstream"
        );
        assert_eq!(step[4], [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn in_place_materializes_the_whole_predicate_field_before_overwriting() {
        // If overwritten RGB or alpha fed later predicate reads, the first
        // pixel (now [0,0,0,coverage]) would look keyed and pull the boundary
        // one sample closer for every later pixel.
        let prepared = pair_matte(0.5);
        let mut row = vec![white(), white(), white(), white(), white(), black()];
        run_in_place(&mut row, 6, 1, &prepared);
        assert_close(row[0][3], 1.0, "row x=0 D=5");
        assert_close(
            row[1][3],
            1.0,
            "row x=1 D=4, not D=1 from the overwritten x=0",
        );
        assert_close(row[2][3], 1.0, "row x=2 D=3");
        assert_close(row[3][3], 1.0, "row x=3 D=2");
        assert_close(row[4][3], 0.5, "row x=4 D=1");
        assert_close(row[5][3], 0.0, "row keyed sample");
        assert_black_rgb(&row);

        let mut column = vec![white(), white(), white(), white(), black()];
        run_in_place(&mut column, 1, 5, &prepared);
        assert_close(column[0][3], 1.0, "column y=0 D=4");
        assert_close(
            column[1][3],
            1.0,
            "column y=1 D=3, not D=1 from the overwritten y=0",
        );
        assert_close(column[2][3], 1.0, "column y=2 D=2");
        assert_close(column[3][3], 0.5, "column y=3 D=1");
        assert_close(column[4][3], 0.0, "column keyed sample");
        assert_black_rgb(&column);
    }

    #[test]
    fn in_place_handles_empty_frames_and_reports_typed_extent_errors() {
        let prepared = pair_matte(0.0);
        let mut infallible = || Ok::<(), Infallible>(());
        let mut empty: Vec<[f32; 4]> = Vec::new();
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(&mut empty, 0, 0, &prepared, &mut infallible),
            Ok(())
        );
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(&mut empty, 0, 5, &prepared, &mut infallible),
            Ok(())
        );
        let mut ignored = vec![white(); 2];
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(
                &mut ignored,
                0,
                5,
                &prepared,
                &mut infallible,
            ),
            Ok(())
        );
        assert_eq!(
            ignored,
            vec![white(); 2],
            "an empty extent is a no-op, even with tail samples"
        );
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(
                &mut empty,
                usize::MAX,
                2,
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::ExtentOverflow)
        );
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(
                &mut empty,
                usize::MAX,
                1,
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::FrameTooSmall { expected: usize::MAX, actual: 0 })
        );
        let mut short = vec![white(); 5];
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(&mut short, 3, 2, &prepared, &mut infallible),
            Err(LumaKeyMatteError::FrameTooSmall { expected: 6, actual: 5 })
        );
        assert_eq!(
            short,
            vec![white(); 5],
            "a rejected frame must not be mutated"
        );
        let mut padded = vec![white(); 8];
        assert_eq!(
            apply_luma_key_matte_rgba_f32_controlled(&mut padded, 3, 2, &prepared, &mut infallible),
            Ok(())
        );
        for pixel in &padded[..6] {
            assert_eq!(*pixel, [0.0, 0.0, 0.0, 1.0]);
        }
        assert_eq!(
            &padded[6..],
            &[white(), white()],
            "tail samples beyond width*height are untouched"
        );
    }

    // ── ROI helper geometry, tiles, and brute-force oracle parity ──────────

    #[test]
    fn roi_helper_reports_typed_geometry_and_extent_errors() {
        let prepared = pair_matte(0.0);
        let mut infallible = || Ok::<(), Infallible>(());
        let source = vec![black(); 16];
        let outside = luma_key_mask_roi(
            &source,
            4,
            4,
            EffectPixelRoi::new(2, 1, 3, 2),
            &prepared,
            &mut infallible,
        );
        assert_eq!(
            outside,
            Err(LumaKeyMatteError::RoiOutsideFrame {
                x: 2,
                y: 1,
                width: 3,
                height: 2,
                frame_width: 4,
                frame_height: 4,
            })
        );
        for roi in [
            EffectPixelRoi::new(4, 0, 1, 1),
            EffectPixelRoi::new(0, 4, 1, 1),
            EffectPixelRoi::new(3, 3, 2, 2),
            EffectPixelRoi::new(u32::MAX, 0, 1, 1),
            EffectPixelRoi::new(0, 0, 5, 1),
            EffectPixelRoi::new(5, 0, 0, 0),
            EffectPixelRoi::new(0, 5, 0, 0),
        ] {
            let result = luma_key_mask_roi(&source, 4, 4, roi, &prepared, &mut infallible);
            assert!(
                matches!(result, Err(LumaKeyMatteError::RoiOutsideFrame { .. })),
                "ROI {roi:?} must be rejected"
            );
        }
        // Empty rectangles on the right/bottom boundary are valid and return
        // an empty result without reading any samples.
        for roi in [
            EffectPixelRoi::new(4, 0, 0, 0),
            EffectPixelRoi::new(0, 4, 0, 0),
            EffectPixelRoi::new(4, 4, 0, 0),
            EffectPixelRoi::new(2, 2, 0, 2),
            EffectPixelRoi::new(0, 0, 0, 0),
        ] {
            let result = luma_key_mask_roi(&source, 4, 4, roi, &prepared, &mut infallible);
            assert_eq!(result, Ok(Vec::new()), "empty ROI {roi:?}");
        }
        // Frame capacity is checked before ROI containment and nothing is
        // allocated for a rejected request.
        assert_eq!(
            luma_key_mask_roi(
                &[],
                usize::MAX,
                2,
                EffectPixelRoi::new(0, 0, 1, 1),
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::ExtentOverflow)
        );
        assert_eq!(
            luma_key_mask_roi(
                &[],
                usize::MAX,
                1,
                EffectPixelRoi::new(0, 0, 1, 0),
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::FrameTooSmall { expected: usize::MAX, actual: 0 })
        );
        assert_eq!(
            luma_key_mask_roi(
                &source[..12],
                4,
                4,
                EffectPixelRoi::new(0, 0, 4, 4),
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::FrameTooSmall { expected: 16, actual: 12 })
        );
        assert_eq!(
            luma_key_mask_roi(
                &source[..12],
                4,
                4,
                EffectPixelRoi::new(2, 1, 3, 2),
                &prepared,
                &mut infallible,
            ),
            Err(LumaKeyMatteError::FrameTooSmall { expected: 16, actual: 12 }),
            "frame capacity is reported before ROI containment"
        );
        // Extra tail samples beyond width*height are ignored.
        let mut padded = source.clone();
        padded.extend_from_slice(&[white(), white(), white(), white()]);
        let full = luma_key_mask_roi(
            &padded,
            4,
            4,
            EffectPixelRoi::new(0, 0, 4, 4),
            &prepared,
            &mut infallible,
        );
        assert_eq!(full, Ok(vec![0.0; 16]));
    }

    #[test]
    fn halo_band_reaches_large_chebyshev_offsets_and_matches_the_oracle() {
        // S=+5: the nearest keyed sample to (5, 3) is at offset (1, 5), i.e.
        // squared distance 26. A Chebyshev-6 search is required by the contract.
        let width = 10;
        let height = 12;
        let mut source = vec![white(); width * height];
        source[8 * width + 6] = black();
        let prepared = pair_matte(5.0);
        assert_eq!(prepared.required_input_halo_pixels(), 6);
        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        assert_close(
            alpha_at(&pixels, width, 5, 3),
            26.0_f32.sqrt() - 5.0,
            "D=sqrt26 at S=+5",
        );
        assert_close(
            alpha_at(&pixels, width, 3, 3),
            34.0_f32.sqrt() - 5.0,
            "D=sqrt34 at S=+5",
        );
        assert_close(alpha_at(&pixels, width, 6, 2), 1.0, "D=6 saturates at S=+5");
        assert_close(
            alpha_at(&pixels, width, 5, 4),
            0.0,
            "D=sqrt17 erodes at S=+5",
        );
        assert_close(
            alpha_at(&pixels, width, 4, 4),
            0.0,
            "D=sqrt20 erodes at S=+5",
        );
        let expected = oracle_thin(&oracle_predicate(&source, &prepared), width, height, 5.0);
        for (index, pixel) in pixels.iter().enumerate() {
            assert_eq!(
                pixel[3].to_bits(),
                expected[index].to_bits(),
                "S=+5 halo oracle index {index}"
            );
        }

        // S=-4.9: a retained seed reaches a keyed sample five samples away
        // vertically. The band is h=5; offsets with D>5.9 clamp back to zero.
        let width = 13;
        let height = 13;
        let mut source = vec![black(); width * height];
        source[6 * width + 6] = white();
        let prepared = pair_matte(-4.9);
        assert_eq!(prepared.required_input_halo_pixels(), 5);
        let mut pixels = source.clone();
        run_in_place(&mut pixels, width, height, &prepared);
        assert_black_rgb(&pixels);
        assert_close(
            alpha_at(&pixels, width, 6, 1),
            0.9,
            "D=5 vertical at S=-4.9",
        );
        assert_close(
            alpha_at(&pixels, width, 9, 1),
            1.0 - 34.0_f32.sqrt() + 4.9,
            "D=sqrt34 at S=-4.9",
        );
        assert_close(
            alpha_at(&pixels, width, 8, 0),
            0.0,
            "D=sqrt40 is zero at S=-4.9",
        );
        assert_close(
            alpha_at(&pixels, width, 11, 1),
            0.0,
            "D=sqrt50 is zero at S=-4.9",
        );
        assert_close(alpha_at(&pixels, width, 6, 0), 0.0, "D=6 is zero at S=-4.9");
        let expected = oracle_thin(&oracle_predicate(&source, &prepared), width, height, -4.9);
        for (index, pixel) in pixels.iter().enumerate() {
            assert_eq!(
                pixel[3].to_bits(),
                expected[index].to_bits(),
                "S=-4.9 halo oracle index {index}"
            );
        }
        // A tile away from the seed still sees it through the halo band.
        let tile = run_roi(
            &source,
            width,
            height,
            EffectPixelRoi::new(5, 0, 5, 2),
            &prepared,
        );
        for row in 0..2 {
            for column in 0..5 {
                let index = row * width + 5 + column;
                assert_eq!(
                    tile[row * 5 + column].to_bits(),
                    pixels[index][3].to_bits(),
                    "S=-4.9 halo tile at ({},{row})",
                    5 + column
                );
            }
        }
    }

    #[test]
    fn full_frame_tiles_and_roi_match_the_brute_force_oracle() {
        let width = 23;
        let height = 19;
        let source = rich_source(width, height);
        let radii = [
            -5.0_f32, -4.9, -2.0, -1.4, -1.0, -0.5, -0.3, -0.1, 0.0, 0.1, 0.3, 0.5, 1.0, 1.4, 2.0,
            4.9, 5.0,
        ];
        let full_roi = EffectPixelRoi::new(0, 0, width as u32, height as u32);
        for &thin in &radii {
            let prepared = pair_matte(thin);
            let expected_halo = if thin == 0.0 {
                0
            } else {
                thin.abs().floor() as u32 + 1
            };
            assert_eq!(
                prepared.required_input_halo_pixels(),
                expected_halo,
                "halo S={thin}"
            );
            let predicate = oracle_predicate(&source, &prepared);
            let expected = oracle_thin(&predicate, width, height, thin);

            // Full-frame in-place kernel equals the unrestricted brute-force oracle.
            let mut full = source.clone();
            run_in_place(&mut full, width, height, &prepared);
            assert_matte_bits(&full, &expected, &format!("full frame S={thin}"));

            // ROI helper over the complete frame equals the full-frame bits.
            let mask = run_roi(&source, width, height, full_roi, &prepared);
            assert_eq!(mask.len(), width * height);
            for (index, &coverage) in mask.iter().enumerate() {
                assert_eq!(
                    coverage.to_bits(),
                    full[index][3].to_bits(),
                    "full ROI S={thin} index {index}"
                );
            }

            // 1x1 tiles: every pixel is computed with its real frame halo.
            for y in 0..height {
                for x in 0..width {
                    let tile = run_roi(
                        &source,
                        width,
                        height,
                        EffectPixelRoi::new(x as u32, y as u32, 1, 1),
                        &prepared,
                    );
                    assert_eq!(tile.len(), 1);
                    assert_eq!(
                        tile[0].to_bits(),
                        full[y * width + x][3].to_bits(),
                        "1x1 tile S={thin} at ({x},{y})"
                    );
                }
            }

            // Full-height column strips.
            for x in 0..width {
                let tile = run_roi(
                    &source,
                    width,
                    height,
                    EffectPixelRoi::new(x as u32, 0, 1, height as u32),
                    &prepared,
                );
                assert_eq!(tile.len(), height);
                for y in 0..height {
                    assert_eq!(
                        tile[y].to_bits(),
                        full[y * width + x][3].to_bits(),
                        "column strip S={thin} at ({x},{y})"
                    );
                }
            }

            // Full-width row strips.
            for y in 0..height {
                let tile = run_roi(
                    &source,
                    width,
                    height,
                    EffectPixelRoi::new(0, y as u32, width as u32, 1),
                    &prepared,
                );
                assert_eq!(tile.len(), width);
                for x in 0..width {
                    assert_eq!(
                        tile[x].to_bits(),
                        full[y * width + x][3].to_bits(),
                        "row strip S={thin} at ({x},{y})"
                    );
                }
            }

            // 17x13 tiles, including partial right and bottom edge tiles.
            for top in (0..height).step_by(13) {
                for left in (0..width).step_by(17) {
                    let tile_width = (width - left).min(17);
                    let tile_height = (height - top).min(13);
                    let tile = run_roi(
                        &source,
                        width,
                        height,
                        EffectPixelRoi::new(
                            left as u32,
                            top as u32,
                            tile_width as u32,
                            tile_height as u32,
                        ),
                        &prepared,
                    );
                    assert_eq!(tile.len(), tile_width * tile_height);
                    for row in 0..tile_height {
                        for column in 0..tile_width {
                            let index = (top + row) * width + (left + column);
                            assert_eq!(
                                tile[row * tile_width + column].to_bits(),
                                full[index][3].to_bits(),
                                "17x13 tile S={thin} at ({},{})",
                                left + column,
                                top + row
                            );
                        }
                    }
                }
            }
        }
    }

    // ── Checkpoint cadence and error propagation ───────────────────────────

    #[test]
    fn packed_rows_cross_bytes_and_strides_without_expanding_the_budget() {
        let prepared = pair_matte(4.5);
        for pixels in [1, 7, 8, 9, 4095, 4096, 4097, 128 * 1024] {
            assert_eq!(prepared.scratch_bytes(pixels), pixels.div_ceil(8));
            let mut frame = vec![white(); pixels];
            frame[pixels / 2] = black();
            let mut count = 0;
            apply_luma_key_matte_rgba_f32_controlled(&mut frame, pixels, 1, &prepared, &mut || {
                count += 1;
                Ok::<(), Infallible>(())
            })
            .unwrap();
            assert_eq!(count, 3 + 2 * pixels.div_ceil(CHECKPOINT_PIXELS));
            for (i, p) in frame.iter().enumerate() {
                let distance = i.abs_diff(pixels / 2) as f32;
                assert_eq!(p[3], (distance - 4.5).clamp(0., 1.));
            }
        }
    }

    #[test]
    fn checkpoint_is_polled_and_errors_propagate_unchanged() {
        #[derive(Debug, PartialEq, Eq)]
        struct Stop(usize);

        // 13000 pixels => ceil(13000 / 4096) = 4 chunks.
        // S=0: entry + 4 output chunks + final = 6.
        // S=2: entry + 4 predicate chunks + field checkpoint + 4 output chunks + final = 11.
        let width = 130;
        let height = 100;
        let source = stripe_source(width, height, 40);
        for (thin, expected_calls) in [(0.0_f32, 6_usize), (2.0, 11_usize)] {
            let prepared = pair_matte(thin);
            let mut pixels = source.clone();
            let mut calls = 0usize;
            let mut checkpoint = || {
                calls += 1;
                Ok::<(), Infallible>(())
            };
            apply_luma_key_matte_rgba_f32_controlled(
                &mut pixels,
                width,
                height,
                &prepared,
                &mut checkpoint,
            )
            .expect("infallible checkpoint");
            assert_eq!(calls, expected_calls, "checkpoint cadence for thin {thin}");
        }

        // Failure at the first output-chunk checkpoint aborts before mutation.
        for thin in [0.0_f32, 2.0] {
            let prepared = pair_matte(thin);
            let mut pixels = source.clone();
            let mut calls = 0usize;
            let mut checkpoint = || -> Result<(), Stop> {
                calls += 1;
                if calls == 2 {
                    Err(Stop(2))
                } else {
                    Ok(())
                }
            };
            let error = apply_luma_key_matte_rgba_f32_controlled(
                &mut pixels,
                width,
                height,
                &prepared,
                &mut checkpoint,
            )
            .unwrap_err();
            assert_eq!(error, LumaKeyMatteError::Checkpoint(Stop(2)), "thin {thin}");
            assert_eq!(calls, 2, "no checkpoint is polled after the failure");
            assert_eq!(
                pixels, source,
                "the failing checkpoint precedes the first output write for thin {thin}"
            );
        }

        // The entry checkpoint fails before any validation, allocation, or write.
        let mut pixels = source.clone();
        let mut calls = 0usize;
        let mut checkpoint = || -> Result<(), Stop> {
            calls += 1;
            Err(Stop(1))
        };
        let error = apply_luma_key_matte_rgba_f32_controlled(
            &mut pixels,
            width,
            height,
            &pair_matte(2.0),
            &mut checkpoint,
        )
        .unwrap_err();
        assert_eq!(error, LumaKeyMatteError::Checkpoint(Stop(1)));
        assert_eq!(calls, 1);
        assert_eq!(pixels, source, "entry checkpoint fails before any mutation");

        // ROI helper: full frame with 437 pixels => one field/output chunk.
        // S=0: entry + output chunk + final = 3.
        // S=2: entry + band chunk + post-field checkpoint + output chunk + final = 5.
        let source = rich_source(23, 19);
        for (thin, expected_calls) in [(0.0_f32, 3_usize), (2.0, 5_usize)] {
            let prepared = pair_matte(thin);
            let mut calls = 0usize;
            let mut checkpoint = || {
                calls += 1;
                Ok::<(), Infallible>(())
            };
            let mask = luma_key_mask_roi(
                &source,
                23,
                19,
                EffectPixelRoi::new(0, 0, 23, 19),
                &prepared,
                &mut checkpoint,
            )
            .expect("infallible checkpoint");
            assert_eq!(mask.len(), 23 * 19);
            assert_eq!(
                calls, expected_calls,
                "ROI checkpoint cadence for thin {thin}"
            );
        }

        // A 1x1 ROI with a full halo band still polls entry, field, output, final.
        let mut calls = 0usize;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), Infallible>(())
        };
        let mask = luma_key_mask_roi(
            &source,
            23,
            19,
            EffectPixelRoi::new(11, 7, 1, 1),
            &pair_matte(2.0),
            &mut checkpoint,
        )
        .expect("infallible checkpoint");
        assert_eq!(mask.len(), 1);
        assert_eq!(calls, 5, "1x1 halo-band checkpoint cadence");

        // A ROI checkpoint error propagates unchanged.
        let mut calls = 0usize;
        let mut checkpoint = || -> Result<(), Stop> {
            calls += 1;
            if calls == 3 {
                Err(Stop(3))
            } else {
                Ok(())
            }
        };
        let error = luma_key_mask_roi(
            &source,
            23,
            19,
            EffectPixelRoi::new(0, 0, 23, 19),
            &pair_matte(2.0),
            &mut checkpoint,
        )
        .unwrap_err();
        assert_eq!(error, LumaKeyMatteError::Checkpoint(Stop(3)));
        assert_eq!(calls, 3);
    }
}
