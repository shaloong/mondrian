//! Clean-room CPU Float32 Simple Wire Removal (`builtin.simple_wire_removal`).
//!
//! This is the RES-07 v2 operator. It is intentionally a fresh builtin beside the
//! preserved legacy [`crate::wire_removal`] dialect: the legacy
//! `left/right/both/cross` menu, its grade, kernel, op hash 86 and GPU pass stay
//! unchanged. The clean-room four-style menu is **Fade (1) / Frame Offset (2) /
//! Displace (3, default) / Displace Horizontal (4)**.
//!
//! # Clean-room pixel contract
//!
//! Coordinates are pixel indices at pixel centres: `p = (col, row)`,
//! `A = (point_a_x, point_a_y)`, `B = (point_b_x, point_b_y)`. Geometry is
//! evaluated in `f64` and the colour kernel in `f32`.
//!
//! ```text
//! L     = |B - A|
//! tang  = (B - A) / L
//! n     = (-tang.y, tang.x)                 // left normal
//! s     = (p - A) · n
//! ```
//!
//! A degenerate line (`L <= 1e-6`) or `Thickness <= 0` leaves the whole frame
//! untouched. Band membership is the closed slab `|s| <= T / 2`; it is an
//! infinite slab, not a capped segment. Everything outside the band is never
//! read for sampling and never written, so it stays bit-for-bit identical
//! (including alpha 0 and semi-transparent pixels).
//!
//! For `r = |s| / (T / 2) ∈ [0, 1]` the edge weight is
//!
//! ```text
//! w = clamp((1 - r) / max(Slope, 1e-6), 0, 1)
//! ```
//!
//! so `w = 1` across the whole band interior at `Slope = 0`, the inner half is
//! full strength at the default `0.5`, and `w = 1 - r` at `1`. At the exact
//! band boundary `r = 1` the weight is always zero for every Slope; boundary
//! and outside pixels stay untouched. (This formal contract supersedes the
//! inconsistent "three rows all w=1" example in an early design draft: with
//! `T = 2`, `Slope = 0.5` the rows `s = -1, 0, 1` have `r = 1, 0, 1` and weights
//! `0, 1, 0`.)
//!
//! * **Fade** replaces band coverage by transparency, coverage-correct:
//!   `premul(p) = (RGB(p) * clamp(a), clamp(a))`,
//!   `out_premul = premul(p) * (1 - w)`, then unpremultiplies. `w = 1` is
//!   transparent black; straight RGB is preserved when output alpha is positive.
//! * **Displace** samples two edge-clamped bilinear taps at
//!   `p ± n * D`, `D = T + 1`, from a premultiplied snapshot of the source:
//!   `base = 0.5 * (c+ + c-)`, `mirror = (s >= 0) ? c- : c+`,
//!   `replace = base + (mirror - base) * MirrorBlend`,
//!   `out_premul = premul(p) + (replace - premul(p)) * w`. `MirrorBlend = 0` is
//!   the two-side average, `1` the opposite-side clone, default `0.25` a
//!   premultiplied colour blend of both. `s == 0` ties to `c-`.
//! * **Displace Horizontal** is the same formula with strictly horizontal taps
//!   `q+ = p + (D, 0)`, `q- = p - (D, 0)`; `c+` is the right tap and `c-` the
//!   left tap. The normal is used only for band membership and the mirror-side
//!   tie. A horizontal authored line therefore samples inside its own band; the
//!   style never falls back to normal sampling.
//! * **Frame Offset** uses no spatial displacement and no Mirror Blend. The
//!   temporal executor supplies the straight-alpha `neighbor` frame sampled at
//!   the same pixel of the stage-entering value at `t + frame_shift`. With
//!   `w = 1` the neighbour pixel is copied bit-for-bit; otherwise
//!   `out_premul = premul(current) + (premul(neighbor) - premul(current)) * w`.
//!   A zero frame shift is a bit-identical identity handled by the executor
//!   without calling the kernel.
//!
//! Inert controls are still validated and round-trip, but do not affect pixels
//! or the op's semantic fingerprint: Mirror Blend is only hashed for the two
//! Displace styles, the authored Frame Offset integer only for Frame Offset,
//! and `frame_shift` only for Frame Offset. `-0.0` is canonicalised to `+0.0`
//! in the fingerprint.
//!
//! # Frame Offset timing
//!
//! The builder owns a frame context (exact `frame_rate` and `available_range`).
//! Frame indexing is anchored at `available_range.start`:
//!
//! ```text
//! now    = floor((t - R.start) * fps)
//! last   = ceil(R.duration * fps) - 1
//! target = clamp(now + frame_offset_frames, 0, last)
//! ```
//!
//! If the authored frame offset rounds to zero, or the clamped target equals the
//! current frame, the shift is zero. Otherwise the target instant is
//! `R.start + target * frame_duration` and `frame_shift = target_time - t`.
//! Positive shifts look forward, negative shifts look backward; both stay inside
//! the owner's half-open available range. Clamping is to the visible owner range,
//! never to decoder trim handles: there is no wrap and no black fill. A missing
//! frame context or an out-of-range output time fails closed in the builder.
//!
//! # CPU-only
//!
//! Both spatial styles and Frame Offset are implemented for CPU Float32 only.
//! No WGSL shader, GPU pass or GPU admission is added here. The spatial kernels
//! deterministically partition the rows through `for_each_row_band`; Displace
//! and Displace Horizontal stage one premultiplied source snapshot so rewritten
//! band pixels can never be read by a later sample, while Fade and Frame Offset
//! need no snapshot frame. Frame Offset runs only in the scalar temporal
//! executor and requires the complete raster.

use mondrian_core::automation::PropertyValue;
use mondrian_core::{FramePosition, FrameRounding, Rational, TimelineTime, TimelineTimeError};

use crate::parallel::for_each_row_band;
use crate::resample::sample_bilinear_clamped;

/// Largest band thickness the author surface can express, in pixels.
pub const SIMPLE_WIRE_REMOVAL_MAX_THICKNESS: f32 = 100.0;
/// Largest absolute coordinate the author surface accepts for either point.
pub const SIMPLE_WIRE_REMOVAL_MAX_COORDINATE: f32 = 1_000_000.0;
/// Largest absolute authored frame offset, in frames.
pub const SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET: i32 = 120;
/// Default first line point, in raster pixels.
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A: [f32; 2] = [128.0, 192.0];
/// Default second line point, in raster pixels.
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B: [f32; 2] = [128.0, 64.0];
/// Default band thickness, in pixels.
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS: f32 = 2.0;
/// Default edge softness weight.
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE: f32 = 0.5;
/// Default premultiplied colour blend between the two sides.
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND: f32 = 0.25;
/// Default authored frame offset, in frames (used only by Frame Offset).
pub const SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET: f32 = 5.0;
/// Largest declared temporal envelope, in frames: 120 authored frames plus one
/// frame for sub-frame anchoring and inclusive first/last frames.
pub const SIMPLE_WIRE_REMOVAL_MAX_DECLARED_FRAMES: i64 = 121;

/// Shortest line that still defines a direction, in pixels.
const GEOMETRY_EPSILON: f64 = 1.0e-6;
/// Smallest divisor used when Slope is zero, so the weight stays finite.
const SLOPE_EPSILON: f64 = 1.0e-6;
/// FNV-1a offset basis used by [`SimpleWireRemovalGrade::semantic_fingerprint`].
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime used by [`SimpleWireRemovalGrade::semantic_fingerprint`].
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Versioned domain separator for the semantic fingerprint.
const FINGERPRINT_DOMAIN: &[u8] = b"mondrian.simple-wire-removal-grade.v2\0";

/// The clean-room Simple Wire Removal removal style menu (1..4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SimpleWireRemovalStyle {
    /// Fade the band coverage to transparent black (menu 1).
    Fade,
    /// Sample the same position of another frame's stage-entering value (menu 2).
    FrameOffset,
    /// Average/mirror the two normal-displaced bilinear taps (menu 3, default).
    #[default]
    Displace,
    /// Average/mirror the two strictly horizontal displaced taps (menu 4).
    DisplaceHorizontal,
}

impl SimpleWireRemovalStyle {
    /// Every style in authoring menu order.
    pub const ALL: [Self; 4] = [
        Self::Fade,
        Self::FrameOffset,
        Self::Displace,
        Self::DisplaceHorizontal,
    ];

    /// Stable persistence key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Fade => "fade",
            Self::FrameOffset => "frame_offset",
            Self::Displace => "displace",
            Self::DisplaceHorizontal => "displace_horizontal",
        }
    }

    /// Stable persistence key (alias of [`Self::as_key`]).
    #[must_use]
    pub const fn key(self) -> &'static str {
        self.as_key()
    }

    /// Parses a persistence key.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "fade" => Some(Self::Fade),
            "frame_offset" => Some(Self::FrameOffset),
            "displace" => Some(Self::Displace),
            "displace_horizontal" => Some(Self::DisplaceHorizontal),
            _ => None,
        }
    }

    /// Zero-based value used by hashes and packed controls.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Fade => 0,
            Self::FrameOffset => 1,
            Self::Displace => 2,
            Self::DisplaceHorizontal => 3,
        }
    }

    /// One-based authoring menu value.
    #[must_use]
    pub const fn as_menu(self) -> i64 {
        self.as_u32() as i64 + 1
    }

    /// Parses a one-based authoring menu value.
    #[must_use]
    pub fn from_menu(menu: i64) -> Option<Self> {
        match menu {
            1 => Some(Self::Fade),
            2 => Some(Self::FrameOffset),
            3 => Some(Self::Displace),
            4 => Some(Self::DisplaceHorizontal),
            _ => None,
        }
    }

    /// Menu label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fade => "渐隐",
            Self::FrameOffset => "帧偏移",
            Self::Displace => "置换",
            Self::DisplaceHorizontal => "水平置换",
        }
    }

    /// Whether the style is a single-frame spatial kernel.
    #[must_use]
    pub const fn is_spatial(self) -> bool {
        !self.uses_frame_offset()
    }

    /// Whether the style reads a cross-time sample.
    #[must_use]
    pub const fn uses_frame_offset(self) -> bool {
        matches!(self, Self::FrameOffset)
    }

    /// Whether Mirror Blend participates in the pixel mapping.
    #[must_use]
    pub const fn uses_mirror_blend(self) -> bool {
        matches!(self, Self::Displace | Self::DisplaceHorizontal)
    }

    /// Number of full-frame scratch planes owned by the kernel.
    ///
    /// Displace and Displace Horizontal stage one premultiplied source snapshot
    /// so a sampled tap can never observe a rewritten band pixel. Fade writes
    /// the band in place and Frame Offset reads the neighbour directly.
    #[must_use]
    pub const fn sampling_scratch_frames(self) -> usize {
        match self {
            Self::Displace | Self::DisplaceHorizontal => 1,
            Self::Fade | Self::FrameOffset => 0,
        }
    }
}

/// Why a Simple Wire Removal grade, frame shift or kernel request was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SimpleWireRemovalError {
    /// One of the two line points is not finite or lies outside ±1,000,000 pixels.
    #[error("simple wire removal line point is outside the declared range")]
    Point,
    /// The band thickness is not finite or lies outside `[0, 100]` pixels.
    #[error("simple wire removal thickness is outside the declared range")]
    Thickness,
    /// The slope is not finite or lies outside `[0, 1]`.
    #[error("simple wire removal slope is outside the declared range")]
    Slope,
    /// The mirror blend is not finite or lies outside `[0, 1]`.
    #[error("simple wire removal mirror blend is outside the declared range")]
    MirrorBlend,
    /// The authored frame offset lies outside `[-120, 120]` frames.
    #[error("simple wire removal frame offset is outside the declared range")]
    FrameOffset,
    /// `frame_shift` presence must exactly match the Frame Offset style.
    #[error("simple wire removal frame shift must be present exactly for the frame offset style")]
    FrameShift,
}

impl SimpleWireRemovalError {
    /// Authored parameter whose validation failed, for host diagnostics.
    #[must_use]
    pub const fn parameter(self) -> &'static str {
        match self {
            Self::Point => "point",
            Self::Thickness => "thickness",
            Self::Slope => "slope",
            Self::MirrorBlend => "mirror_blend",
            Self::FrameOffset => "frame_offset",
            Self::FrameShift => "frame_shift",
        }
    }
}

/// Failure of exact Frame Offset timing against the owner frame grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SimpleWireRemovalTimingError {
    /// The output time lies outside the clip's half-open available range.
    #[error("simple wire removal time must lie inside the clip's half-open available range")]
    OutOfRange,
    /// Exact rational frame arithmetic overflowed.
    #[error("simple wire removal frame offset arithmetic failed: {0}")]
    Time(#[from] TimelineTimeError),
}

/// A validated clean-room Simple Wire Removal grade.
///
/// All nine authored controls are stored and validated here. Style capability
/// predicates decide which of them are semantically active; the op-level
/// `frame_shift` is kept separately because it is derived from the owner frame
/// grid rather than authored directly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimpleWireRemovalGrade {
    point_a: [f32; 2],
    point_b: [f32; 2],
    style: SimpleWireRemovalStyle,
    thickness: f32,
    slope: f32,
    mirror_blend: f32,
    frame_offset: i32,
}

impl SimpleWireRemovalGrade {
    /// Validate all nine authored controls.
    ///
    /// Ranges are inclusive. `-0.0` is accepted (and canonicalised only in the
    /// semantic fingerprint). The frame offset is an already-rounded integer in
    /// `[-120, 120]`; the builder rounds the authored float half away from zero
    /// and rejects values that round out of range.
    pub fn new(
        point_a: [f32; 2],
        point_b: [f32; 2],
        style: SimpleWireRemovalStyle,
        thickness: f32,
        slope: f32,
        mirror_blend: f32,
        frame_offset: i32,
    ) -> Result<Self, SimpleWireRemovalError> {
        for point in [point_a, point_b] {
            for coordinate in point {
                if !coordinate.is_finite() || coordinate.abs() > SIMPLE_WIRE_REMOVAL_MAX_COORDINATE
                {
                    return Err(SimpleWireRemovalError::Point);
                }
            }
        }
        if !thickness.is_finite() || !(0.0..=SIMPLE_WIRE_REMOVAL_MAX_THICKNESS).contains(&thickness)
        {
            return Err(SimpleWireRemovalError::Thickness);
        }
        if !slope.is_finite() || !(0.0..=1.0).contains(&slope) {
            return Err(SimpleWireRemovalError::Slope);
        }
        if !mirror_blend.is_finite() || !(0.0..=1.0).contains(&mirror_blend) {
            return Err(SimpleWireRemovalError::MirrorBlend);
        }
        if !(-SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET..=SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET)
            .contains(&frame_offset)
        {
            return Err(SimpleWireRemovalError::FrameOffset);
        }
        Ok(Self {
            point_a,
            point_b,
            style,
            thickness,
            slope,
            mirror_blend,
            frame_offset,
        })
    }

    /// First point of the authored line.
    #[must_use]
    pub const fn point_a(&self) -> [f32; 2] {
        self.point_a
    }

    /// Second point of the authored line.
    #[must_use]
    pub const fn point_b(&self) -> [f32; 2] {
        self.point_b
    }

    /// Removal style.
    #[must_use]
    pub const fn style(&self) -> SimpleWireRemovalStyle {
        self.style
    }

    /// Band thickness in pixels.
    #[must_use]
    pub const fn thickness(&self) -> f32 {
        self.thickness
    }

    /// Edge softness weight in `[0, 1]`.
    #[must_use]
    pub const fn slope(&self) -> f32 {
        self.slope
    }

    /// Premultiplied colour blend toward the opposite-side sample.
    #[must_use]
    pub const fn mirror_blend(&self) -> f32 {
        self.mirror_blend
    }

    /// Authored integer frame offset in frames.
    #[must_use]
    pub const fn frame_offset(&self) -> i32 {
        self.frame_offset
    }

    /// Whether the grade leaves the whole frame untouched (degenerate line or
    /// non-positive thickness).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.thickness <= 0.0 || self.unit_frame().is_none()
    }

    /// Unit tangent and left normal of the authored line, or `None` for a
    /// degenerate line.
    #[must_use]
    fn unit_frame(&self) -> Option<([f64; 2], [f64; 2])> {
        let delta_x = f64::from(self.point_b[0]) - f64::from(self.point_a[0]);
        let delta_y = f64::from(self.point_b[1]) - f64::from(self.point_a[1]);
        let length = delta_x.hypot(delta_y);
        if !length.is_finite() || length <= GEOMETRY_EPSILON {
            return None;
        }
        let tangent = [delta_x / length, delta_y / length];
        let normal = [-delta_y / length, delta_x / length];
        Some((tangent, normal))
    }

    /// Signed band coordinate and edge weight of one pixel, or `None` outside
    /// the closed slab (and for an identity grade).
    fn band_geometry(&self, column: usize, row: usize, normal: [f64; 2]) -> Option<(f64, f32)> {
        let pixel = [f64::from(column as f32), f64::from(row as f32)];
        let offset = [
            pixel[0] - f64::from(self.point_a[0]),
            pixel[1] - f64::from(self.point_a[1]),
        ];
        let signed = offset[0] * normal[0] + offset[1] * normal[1];
        let thickness = f64::from(self.thickness);
        let half = thickness * 0.5;
        if half <= 0.0 || signed.is_nan() || signed.abs() > half {
            return None;
        }
        let radius = signed.abs() / half;
        let slope = f64::from(self.slope).max(SLOPE_EPSILON);
        let weight = ((1.0 - radius) / slope).clamp(0.0, 1.0) as f32;
        Some((signed, weight))
    }

    /// Band-edge weight of one pixel, or `None` when the pixel is outside the
    /// slab (or the grade is the identity).
    ///
    /// Inside the slab the value lies in `[0, 1]`; the exact closed boundary
    /// `r = 1` always reports `0.0` for every Slope. This is a public inspection
    /// helper for tests and diagnostics, not an extra authoring control.
    #[must_use]
    pub fn band_weight(&self, column: usize, row: usize) -> Option<f32> {
        let (_, normal) = self.unit_frame()?;
        self.band_geometry(column, row, normal).map(|(_, weight)| weight)
    }

    /// Check the op-level `frame_shift` invariant: it must be present exactly
    /// when the style is Frame Offset. `Some(0)` is legal and still forces a
    /// temporal node.
    pub fn validate_frame_shift(
        &self,
        frame_shift: Option<TimelineTime>,
    ) -> Result<(), SimpleWireRemovalError> {
        if self.style.uses_frame_offset() == frame_shift.is_some() {
            Ok(())
        } else {
            Err(SimpleWireRemovalError::FrameShift)
        }
    }

    /// Stable FNV-1a semantic fingerprint over the controls that can affect the
    /// operation's pixels (plus its exact temporal identity).
    ///
    /// Style is always included. The four point coordinates, thickness and
    /// slope are always included. Mirror Blend is hashed only for Displace and
    /// Displace Horizontal. The authored Frame Offset integer and the exact
    /// `frame_shift` (presence marker, numerator, denominator) are hashed only
    /// for Frame Offset. Negative zero is canonicalised to positive zero for
    /// every hashed float so `-0.0` and `+0.0` share one identity.
    #[must_use]
    pub fn semantic_fingerprint(&self, frame_shift: Option<TimelineTime>) -> u64 {
        let mut hash = FNV1A_OFFSET_BASIS;
        fnv1a_write(&mut hash, FINGERPRINT_DOMAIN);
        fnv1a_write(&mut hash, &[self.style.as_u32() as u8]);
        for value in [
            self.point_a[0],
            self.point_a[1],
            self.point_b[0],
            self.point_b[1],
            self.thickness,
            self.slope,
        ] {
            fnv1a_write(&mut hash, &canonical_bits(value).to_le_bytes());
        }
        if self.style.uses_mirror_blend() {
            fnv1a_write(&mut hash, &canonical_bits(self.mirror_blend).to_le_bytes());
        }
        if self.style.uses_frame_offset() {
            fnv1a_write(&mut hash, &self.frame_offset.to_le_bytes());
            write_frame_shift(&mut hash, frame_shift);
        } else if let Some(shift) = frame_shift {
            // Invalid for a spatial style, but keeping the marker in the hash
            // prevents a malformed op from colliding with its valid twin.
            fnv1a_write(&mut hash, &[1]);
            write_time(&mut hash, shift);
        }
        hash
    }
}

/// Exact sign-preserving bit canonicalisation: `-0.0` maps to `+0.0`.
fn canonical_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0_f32.to_bits()
    } else {
        value.to_bits()
    }
}

fn write_time(hash: &mut u64, time: TimelineTime) {
    fnv1a_write(hash, &time.numerator().to_le_bytes());
    fnv1a_write(hash, &time.denominator().to_le_bytes());
}

fn write_frame_shift(hash: &mut u64, frame_shift: Option<TimelineTime>) {
    match frame_shift {
        Some(shift) => {
            fnv1a_write(hash, &[1]);
            write_time(hash, shift);
        }
        None => fnv1a_write(hash, &[0]),
    }
}

/// Append bytes to an FNV-1a hash.
fn fnv1a_write(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(FNV1A_PRIME);
    }
}

/// Exact frame-grid shift from the output instant to the Frame Offset target.
///
/// Returns [`TimelineTime::ZERO`] when the authored offset is zero or the
/// clamped target frame is the frame currently containing `time`. Positive
/// shifts look forward; negative shifts look backward. `time` must lie inside
/// `frame.available_range()`; there is no fallback grid.
pub(crate) fn frame_offset_shift(
    frame: crate::EffectFrameContext,
    time: TimelineTime,
    frame_offset_frames: i32,
) -> Result<TimelineTime, SimpleWireRemovalTimingError> {
    let range = frame.available_range();
    if !range.contains(time)? {
        return Err(SimpleWireRemovalTimingError::OutOfRange);
    }
    let fps = frame.frame_rate();
    let local = time.checked_sub(range.start)?;
    let now = local.to_frame_position(fps, FrameRounding::Floor)?.frame;
    let last = range
        .duration
        .to_frame_position(fps, FrameRounding::Ceil)?
        .frame
        .checked_sub(1)
        .ok_or(TimelineTimeError::Overflow)?;
    let target = now
        .checked_add(i64::from(frame_offset_frames))
        .ok_or(TimelineTimeError::Overflow)?
        .clamp(0, last);
    if frame_offset_frames == 0 || target == now {
        return Ok(TimelineTime::ZERO);
    }
    let target_time = range.start.checked_add(TimelineTime::from_frame_position(
        FramePosition::new(target, Rational::new(fps.den, fps.num)),
    )?)?;
    Ok(target_time.checked_sub(time)?)
}

/// Whether one authored property is currently animation-driven.
fn parameter_is_animated(
    effect: &crate::EffectNode,
    parameter_id: &mondrian_core::ParameterId,
) -> bool {
    effect.properties.iter().any(|(_, property)| {
        property.descriptor.parameter_id() == parameter_id
            && property.is_enabled()
            && property.is_animated()
    })
}

/// Best-effort static identity proof for the geometry controls.
///
/// Only called when none of the geometry properties is animated, so the values
/// at `TimelineTime::ZERO` are the authored static values. Invalid controls are
/// reported as "may apply" so the contract stays finite; the builder remains
/// the fail-closed authority and rejects them.
fn static_geometry_is_identity(effect: &crate::EffectNode) -> bool {
    let value = |key: &str, fallback: f32| {
        let id = crate::EffectType::SimpleWireRemoval
            .parameter_id(key)
            .expect("builtin parameter");
        effect.evaluate_f32_parameter(&id, TimelineTime::ZERO, fallback)
    };
    let grade = SimpleWireRemovalGrade::new(
        [
            value("point_a_x", SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A[0]),
            value("point_a_y", SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_A[1]),
        ],
        [
            value("point_b_x", SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B[0]),
            value("point_b_y", SIMPLE_WIRE_REMOVAL_DEFAULT_POINT_B[1]),
        ],
        SimpleWireRemovalStyle::Displace,
        value("thickness", SIMPLE_WIRE_REMOVAL_DEFAULT_THICKNESS),
        SIMPLE_WIRE_REMOVAL_DEFAULT_SLOPE,
        SIMPLE_WIRE_REMOVAL_DEFAULT_MIRROR_BLEND,
        0,
    );
    grade.is_ok_and(|grade| grade.is_identity())
}

/// Declared primary temporal input extent for one authored Simple Wire Removal.
///
/// Spatial styles always read the current frame. Frame Offset reads another
/// frame only when the authored offset is animated or its static value rounds
/// to a nonzero integer, and when the geometry can actually apply (a statically
/// degenerate line or `Thickness <= 0` emits no node and stays current). The
/// finite envelope is symmetric `min(121 * frame_duration, owner duration)`,
/// because a positive offset can look forward and a negative one backward even
/// for a static value. Without a frame context or on arithmetic overflow the
/// floor is `UNBOUNDED`; the builder still fails closed for Frame Offset.
pub(crate) fn author_time_extent(
    effect: &crate::EffectNode,
    frame_context: Option<crate::EffectFrameContext>,
) -> crate::EffectTemporalInputExtent {
    use crate::EffectTemporalInputExtent;

    let id = |key: &str| {
        crate::EffectType::SimpleWireRemoval
            .parameter_id(key)
            .expect("builtin Simple Wire Removal parameter")
    };
    let style = match effect.evaluate_parameter(&id("removal_style"), TimelineTime::ZERO) {
        Some(PropertyValue::Enum(key)) => {
            SimpleWireRemovalStyle::from_key(&key).unwrap_or_default()
        }
        _ => SimpleWireRemovalStyle::default(),
    };
    if !style.uses_frame_offset() {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let offset_id = id("frame_offset");
    let offset_animated = parameter_is_animated(effect, &offset_id);
    let static_offset = if offset_animated {
        None
    } else {
        match effect.evaluate_parameter(&offset_id, TimelineTime::ZERO) {
            None => Some(SIMPLE_WIRE_REMOVAL_DEFAULT_FRAME_OFFSET as i32),
            Some(PropertyValue::Float(value))
                if value.is_finite()
                    && value.round() >= -(SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET as f32)
                    && value.round() <= SIMPLE_WIRE_REMOVAL_MAX_FRAME_OFFSET as f32 =>
            {
                Some(value.round() as i32)
            }
            Some(_) => return EffectTemporalInputExtent::UNBOUNDED,
        }
    };
    let temporal_offset = offset_animated || static_offset.is_some_and(|frames| frames != 0);
    if !temporal_offset {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let geometry_keys = [
        "point_a_x",
        "point_a_y",
        "point_b_x",
        "point_b_y",
        "thickness",
    ];
    let geometry_animated = geometry_keys.iter().any(|key| parameter_is_animated(effect, &id(key)));
    if !geometry_animated && static_geometry_is_identity(effect) {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let Some(frame) = frame_context else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let fps = frame.frame_rate();
    let Some(numerator) = fps.den.checked_mul(SIMPLE_WIRE_REMOVAL_MAX_DECLARED_FRAMES) else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let Ok(max_span) = TimelineTime::new(numerator, fps.num) else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let span = max_span.min(frame.available_range().duration);
    let finite = crate::EffectTemporalSpan::Finite(span);
    EffectTemporalInputExtent { past: finite, future: finite }
}

/// Failure of the cancellable frame adapters, preserving both failure kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleWireRemovalControlledError<E> {
    /// The caller's cancellation checkpoint failed.
    Checkpoint(E),
    /// A raster slice length does not equal `width * height`.
    ExtentMismatch {
        /// Pixel count implied by the supplied raster dimensions.
        expected: usize,
        /// Length of the supplied slice.
        actual: usize,
    },
}

impl<E: std::fmt::Display> std::fmt::Display for SimpleWireRemovalControlledError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => {
                write!(formatter, "simple wire removal checkpoint failed: {error}")
            }
            Self::ExtentMismatch { expected, actual } => write!(
                formatter,
                "simple wire removal raster extent mismatch: expected {expected} pixels, got {actual}"
            ),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for SimpleWireRemovalControlledError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentMismatch { .. } => None,
        }
    }
}

fn checked_extent<E>(
    width: usize,
    height: usize,
    actual: usize,
) -> Result<usize, SimpleWireRemovalControlledError<E>> {
    let Some(expected) = width.checked_mul(height) else {
        return Err(SimpleWireRemovalControlledError::ExtentMismatch {
            expected: usize::MAX,
            actual,
        });
    };
    if expected != actual {
        return Err(SimpleWireRemovalControlledError::ExtentMismatch { expected, actual });
    }
    Ok(expected)
}

/// Premultiply one straight-alpha sample with clamped alpha exactly as the
/// contract writes it; RGB is never clamped.
fn premultiplied(pixel: [f32; 4]) -> [f32; 4] {
    let alpha = pixel[3].clamp(0.0, 1.0);
    [pixel[0] * alpha, pixel[1] * alpha, pixel[2] * alpha, alpha]
}

/// Convert one premultiplied sample back to straight alpha using the shared
/// coverage canonicalisation (exact zero coverage becomes transparent black).
fn straight_sample(premultiplied: [f32; 4]) -> [f32; 4] {
    crate::coverage::straight_rgba_from_premultiplied(premultiplied)
}

/// Apply the Fade formula to one band pixel. Returns the replacement pixel, or
/// `None` when the weight is zero and the pixel must stay bit-identical.
fn fade_pixel(pixel: [f32; 4], weight: f32) -> Option<[f32; 4]> {
    if weight <= 0.0 {
        return None;
    }
    let premul = premultiplied(pixel);
    let remaining = 1.0 - weight;
    Some(straight_sample([
        premul[0] * remaining,
        premul[1] * remaining,
        premul[2] * remaining,
        premul[3] * remaining,
    ]))
}

/// Run one Displace/Horizontal pass over a stub-free pixel position using an
/// explicit current straight pixel (tests and the in-place kernel share it).
#[allow(clippy::too_many_arguments)]
fn displace_pixel_at(
    grade: &SimpleWireRemovalGrade,
    source: &[[f32; 4]],
    width: usize,
    height: usize,
    column: usize,
    row: usize,
    signed: f64,
    weight: f32,
    normal: [f64; 2],
    horizontal: bool,
    current_pixel: [f32; 4],
) -> Option<[f32; 4]> {
    if weight <= 0.0 {
        return None;
    }
    let displacement = f64::from(grade.thickness) + 1.0;
    let (positive_position, negative_position) = if horizontal {
        (
            [column as f64 + displacement, row as f64],
            [column as f64 - displacement, row as f64],
        )
    } else {
        (
            [
                column as f64 + normal[0] * displacement,
                row as f64 + normal[1] * displacement,
            ],
            [
                column as f64 - normal[0] * displacement,
                row as f64 - normal[1] * displacement,
            ],
        )
    };
    let positive = sample_bilinear_clamped(
        source,
        width,
        height,
        positive_position[0],
        positive_position[1],
    );
    let negative = sample_bilinear_clamped(
        source,
        width,
        height,
        negative_position[0],
        negative_position[1],
    );
    let mirror = if signed >= 0.0 { negative } else { positive };
    let blend = grade.mirror_blend;
    let mut replace = [0.0_f32; 4];
    for channel in 0..4 {
        let base = 0.5 * (positive[channel] + negative[channel]);
        replace[channel] = base + (mirror[channel] - base) * blend;
    }
    let current = premultiplied(current_pixel);
    let out = if weight >= 1.0 {
        replace
    } else {
        let mut out = [0.0_f32; 4];
        for channel in 0..4 {
            out[channel] = current[channel] + (replace[channel] - current[channel]) * weight;
        }
        out
    };
    Some(straight_sample(out))
}

/// Apply a spatial grade (Fade / Displace / Displace Horizontal) to a whole
/// straight-alpha frame with checkpointing.
///
/// Returns `Ok(true)` when a non-identity spatial grade was applied, `Ok(false)`
/// for an identity grade or a Frame Offset grade (which needs the temporal
/// neighbour frame and is dispatched by the temporal executor only). The two
/// checkpoints (entry plus, for the sampling styles, once after the
/// premultiplied snapshot) both run before the first write, so any checkpoint
/// error leaves the frame bit-identical. Cancellation raised while the row-band
/// pass is running is observed by the caller's next checkpoint; the pass itself
/// is a single atomic commit from the caller's perspective.
pub fn apply_simple_wire_removal_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SimpleWireRemovalGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, SimpleWireRemovalControlledError<E>> {
    let expected = checked_extent(width, height, pixels.len())?;
    if expected == 0 {
        return Ok(false);
    }
    checkpoint().map_err(SimpleWireRemovalControlledError::Checkpoint)?;
    if grade.is_identity() || !grade.style().is_spatial() {
        return Ok(false);
    }
    let (_, normal) = grade.unit_frame().expect("checked non-degenerate line");
    match grade.style() {
        SimpleWireRemovalStyle::Fade => {
            let apply = |first_row: usize, band: &mut [[f32; 4]]| {
                for (offset, row_pixels) in band.chunks_mut(width).enumerate() {
                    let row = first_row + offset;
                    for (column, destination) in row_pixels.iter_mut().enumerate() {
                        let Some((_, weight)) = grade.band_geometry(column, row, normal) else {
                            continue;
                        };
                        if let Some(replacement) = fade_pixel(*destination, weight) {
                            *destination = replacement;
                        }
                    }
                }
            };
            for_each_row_band(pixels, width, 0..height, apply);
            Ok(true)
        }
        SimpleWireRemovalStyle::Displace | SimpleWireRemovalStyle::DisplaceHorizontal => {
            let horizontal = grade.style() == SimpleWireRemovalStyle::DisplaceHorizontal;
            let source: Vec<[f32; 4]> = pixels.iter().copied().map(premultiplied).collect();
            checkpoint().map_err(SimpleWireRemovalControlledError::Checkpoint)?;
            let source_view: &[[f32; 4]] = &source;
            let apply = |first_row: usize, band: &mut [[f32; 4]]| {
                for (offset, row_pixels) in band.chunks_mut(width).enumerate() {
                    let row = first_row + offset;
                    for (column, destination) in row_pixels.iter_mut().enumerate() {
                        let Some((signed, weight)) = grade.band_geometry(column, row, normal)
                        else {
                            continue;
                        };
                        if let Some(replacement) = displace_pixel_at(
                            &grade,
                            source_view,
                            width,
                            height,
                            column,
                            row,
                            signed,
                            weight,
                            normal,
                            horizontal,
                            *destination,
                        ) {
                            *destination = replacement;
                        }
                    }
                }
            };
            for_each_row_band(pixels, width, 0..height, apply);
            Ok(true)
        }
        SimpleWireRemovalStyle::FrameOffset => Ok(false),
    }
}

/// Apply a grade to a whole straight-alpha frame without checkpointing.
///
/// Spatial styles only; Frame Offset needs a neighbour frame and returns
/// `false` here. Returns whether a non-identity spatial grade was applied.
pub fn simple_wire_removal_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SimpleWireRemovalGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_simple_wire_removal_f32_controlled(pixels, width, height, grade, &mut checkpoint)
        .unwrap_or(false)
}

/// Apply the Frame Offset pixel contract to a whole straight-alpha frame.
///
/// `current` and `neighbor` are complete row-major rasters of `width * height`
/// pixels; the neighbour is the stage-entering value sampled at the same
/// `(col, row)` at the target instant. Band pixels with `w = 1` receive the
/// neighbour pixel bit-for-bit; partial weights mix premultiplied coverage;
/// outside-band and `w = 0` pixels stay bit-identical. A non-Frame-Offset style
/// or an identity grade is a no-op (`Ok(false)`).
///
/// One initial checkpoint runs before any write. As with the spatial kernel a
/// cancellation raised while the row pass is running is observed by the
/// caller's next checkpoint; the temporal executor discards the owned frame on
/// any error, so no partial output is published.
pub fn apply_simple_wire_removal_frame_offset_f32_controlled<E>(
    current: &mut [[f32; 4]],
    neighbor: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: &SimpleWireRemovalGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, SimpleWireRemovalControlledError<E>> {
    let expected = checked_extent(width, height, current.len())?;
    let neighbor_expected = checked_extent(width, height, neighbor.len())?;
    debug_assert_eq!(expected, neighbor_expected);
    if expected == 0 {
        return Ok(false);
    }
    checkpoint().map_err(SimpleWireRemovalControlledError::Checkpoint)?;
    if grade.style() != SimpleWireRemovalStyle::FrameOffset || grade.is_identity() {
        return Ok(false);
    }
    let (_, normal) = grade.unit_frame().expect("checked non-degenerate line");
    for row in 0..height {
        let row_start = row * width;
        for column in 0..width {
            let Some((_, weight)) = grade.band_geometry(column, row, normal) else {
                continue;
            };
            if weight <= 0.0 {
                continue;
            }
            let index = row_start + column;
            let target = neighbor[index];
            current[index] = if weight >= 1.0 {
                // Bit-for-bit copy of the straight neighbour pixel.
                target
            } else {
                let current_premul = premultiplied(current[index]);
                let target_premul = premultiplied(target);
                let mut mixed = [0.0_f32; 4];
                for channel in 0..4 {
                    mixed[channel] = current_premul[channel]
                        + (target_premul[channel] - current_premul[channel]) * weight;
                }
                straight_sample(mixed)
            };
        }
    }
    Ok(true)
}

/// Apply the Frame Offset pixel contract without checkpointing.
pub fn simple_wire_removal_frame_offset_f32(
    current: &mut [[f32; 4]],
    neighbor: &[[f32; 4]],
    width: usize,
    height: usize,
    grade: &SimpleWireRemovalGrade,
) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_simple_wire_removal_frame_offset_f32_controlled(
        current,
        neighbor,
        width,
        height,
        grade,
        &mut checkpoint,
    )
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectFrameContext;
    use crate::EffectProjectGeometry;
    use mondrian_core::{SampleAspectRatio, TimelineTimeRange};

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

    fn grade(
        point_a: [f32; 2],
        point_b: [f32; 2],
        style: SimpleWireRemovalStyle,
        thickness: f32,
        slope: f32,
        mirror_blend: f32,
        frame_offset: i32,
    ) -> SimpleWireRemovalGrade {
        SimpleWireRemovalGrade::new(
            point_a,
            point_b,
            style,
            thickness,
            slope,
            mirror_blend,
            frame_offset,
        )
        .expect("valid grade")
    }

    fn close(actual: [f32; 4], expected: [f32; 4], tolerance: f32) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= tolerance,
                "channel {channel}: {actual:?} vs {expected:?}"
            );
        }
    }

    fn close_f32(actual: f32, expected: f32, tolerance: f32) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} vs {expected} (tolerance {tolerance})"
        );
    }

    #[test]
    fn style_menu_keys_and_default_round_trip() {
        assert_eq!(
            SimpleWireRemovalStyle::ALL,
            [
                SimpleWireRemovalStyle::Fade,
                SimpleWireRemovalStyle::FrameOffset,
                SimpleWireRemovalStyle::Displace,
                SimpleWireRemovalStyle::DisplaceHorizontal,
            ]
        );
        assert_eq!(
            SimpleWireRemovalStyle::default(),
            SimpleWireRemovalStyle::Displace
        );
        for (menu, style, key, label) in [
            (1_i64, SimpleWireRemovalStyle::Fade, "fade", "渐隐"),
            (
                2,
                SimpleWireRemovalStyle::FrameOffset,
                "frame_offset",
                "帧偏移",
            ),
            (3, SimpleWireRemovalStyle::Displace, "displace", "置换"),
            (
                4,
                SimpleWireRemovalStyle::DisplaceHorizontal,
                "displace_horizontal",
                "水平置换",
            ),
        ] {
            assert_eq!(style.as_menu(), menu);
            assert_eq!(style.as_u32(), (menu - 1) as u32);
            assert_eq!(SimpleWireRemovalStyle::from_menu(menu), Some(style));
            assert_eq!(style.as_key(), key);
            assert_eq!(style.key(), key);
            assert_eq!(SimpleWireRemovalStyle::from_key(key), Some(style));
            assert_eq!(style.label(), label);
        }
        assert_eq!(SimpleWireRemovalStyle::from_menu(0), None);
        assert_eq!(SimpleWireRemovalStyle::from_menu(5), None);
        assert_eq!(SimpleWireRemovalStyle::from_key("both"), None);
        assert_eq!(SimpleWireRemovalStyle::from_key(""), None);
        // The workbook's default menu value 3 is Displace (not the legacy Both).
        assert_eq!(
            SimpleWireRemovalStyle::from_menu(3),
            Some(SimpleWireRemovalStyle::Displace)
        );
        assert_eq!(
            crate::RemovalStyle::from_menu(3),
            Some(crate::RemovalStyle::Both)
        );
        assert!(SimpleWireRemovalStyle::Fade.is_spatial());
        assert!(!SimpleWireRemovalStyle::Fade.uses_mirror_blend());
        assert!(!SimpleWireRemovalStyle::FrameOffset.is_spatial());
        assert!(SimpleWireRemovalStyle::FrameOffset.uses_frame_offset());
        assert!(!SimpleWireRemovalStyle::FrameOffset.uses_mirror_blend());
        assert!(SimpleWireRemovalStyle::Displace.uses_mirror_blend());
        assert!(SimpleWireRemovalStyle::DisplaceHorizontal.uses_mirror_blend());
        assert_eq!(SimpleWireRemovalStyle::Fade.sampling_scratch_frames(), 0);
        assert_eq!(
            SimpleWireRemovalStyle::FrameOffset.sampling_scratch_frames(),
            0
        );
        assert_eq!(
            SimpleWireRemovalStyle::Displace.sampling_scratch_frames(),
            1
        );
        assert_eq!(
            SimpleWireRemovalStyle::DisplaceHorizontal.sampling_scratch_frames(),
            1
        );
    }

    #[test]
    fn grade_validation_accepts_endpoints_and_rejects_bad_values() {
        let valid = grade(
            [-1_000_000.0, 1_000_000.0],
            [0.0, -0.0],
            SimpleWireRemovalStyle::DisplaceHorizontal,
            100.0,
            1.0,
            1.0,
            -120,
        );
        assert_eq!(valid.point_a(), [-1_000_000.0, 1_000_000.0]);
        assert_eq!(valid.point_b(), [0.0, -0.0]);
        assert_eq!(valid.style(), SimpleWireRemovalStyle::DisplaceHorizontal);
        assert_eq!(valid.thickness(), 100.0);
        assert_eq!(valid.slope(), 1.0);
        assert_eq!(valid.mirror_blend(), 1.0);
        assert_eq!(valid.frame_offset(), -120);
        assert!(SimpleWireRemovalGrade::new(
            [0.0, 0.0],
            [1.0, 0.0],
            SimpleWireRemovalStyle::Fade,
            0.0,
            0.0,
            0.0,
            120
        )
        .is_ok());
        for point in [[f32::NAN, 0.0], [0.0, f32::INFINITY], [1_000_001.0, 0.0]] {
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    point,
                    [0.0; 2],
                    SimpleWireRemovalStyle::Fade,
                    2.0,
                    0.5,
                    0.25,
                    5
                ),
                Err(SimpleWireRemovalError::Point)
            );
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    [0.0; 2],
                    point,
                    SimpleWireRemovalStyle::Fade,
                    2.0,
                    0.5,
                    0.25,
                    5
                ),
                Err(SimpleWireRemovalError::Point)
            );
        }
        for thickness in [-0.1, 100.1, f32::NAN, f32::INFINITY] {
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    [0.0; 2],
                    [1.0, 0.0],
                    SimpleWireRemovalStyle::Fade,
                    thickness,
                    0.5,
                    0.25,
                    5
                ),
                Err(SimpleWireRemovalError::Thickness)
            );
        }
        for slope in [-0.1, 1.1, f32::NAN] {
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    [0.0; 2],
                    [1.0, 0.0],
                    SimpleWireRemovalStyle::Fade,
                    2.0,
                    slope,
                    0.25,
                    5
                ),
                Err(SimpleWireRemovalError::Slope)
            );
        }
        for mirror_blend in [-0.1, 1.1, f32::NAN] {
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    [0.0; 2],
                    [1.0, 0.0],
                    SimpleWireRemovalStyle::Displace,
                    2.0,
                    0.5,
                    mirror_blend,
                    5
                ),
                Err(SimpleWireRemovalError::MirrorBlend)
            );
        }
        for frame_offset in [-121, 121] {
            assert_eq!(
                SimpleWireRemovalGrade::new(
                    [0.0; 2],
                    [1.0, 0.0],
                    SimpleWireRemovalStyle::FrameOffset,
                    2.0,
                    0.5,
                    0.25,
                    frame_offset
                ),
                Err(SimpleWireRemovalError::FrameOffset)
            );
        }
        assert_eq!(SimpleWireRemovalError::Point.parameter(), "point");
        assert_eq!(SimpleWireRemovalError::Thickness.parameter(), "thickness");
        assert_eq!(SimpleWireRemovalError::Slope.parameter(), "slope");
        assert_eq!(
            SimpleWireRemovalError::MirrorBlend.parameter(),
            "mirror_blend"
        );
        assert_eq!(
            SimpleWireRemovalError::FrameOffset.parameter(),
            "frame_offset"
        );
        assert_eq!(
            SimpleWireRemovalError::FrameShift.parameter(),
            "frame_shift"
        );
        for error in [
            SimpleWireRemovalError::Point,
            SimpleWireRemovalError::Thickness,
            SimpleWireRemovalError::Slope,
            SimpleWireRemovalError::MirrorBlend,
            SimpleWireRemovalError::FrameOffset,
            SimpleWireRemovalError::FrameShift,
        ] {
            assert!(!error.to_string().is_empty());
        }
    }

    #[test]
    fn identity_is_degenerate_geometry_or_non_positive_thickness() {
        let good = grade(
            [0.0, 0.0],
            [10.0, 0.0],
            SimpleWireRemovalStyle::Displace,
            2.0,
            0.5,
            0.25,
            0,
        );
        assert!(!good.is_identity());
        for (a, b, t) in [
            ([3.0, 3.0], [3.0, 3.0], 4.0),
            ([0.0, 0.0], [1.0e-7, 0.0], 4.0),
            ([0.0, 0.0], [10.0, 0.0], 0.0),
        ] {
            let identity = grade(a, b, SimpleWireRemovalStyle::Displace, t, 0.5, 0.25, 0);
            assert!(identity.is_identity(), "{a:?} {b:?} T={t}");
        }
        let mut pixels = vec![RED; 16];
        let original = pixels.clone();
        let identity = grade(
            [0.0; 2],
            [0.0; 2],
            SimpleWireRemovalStyle::Fade,
            4.0,
            0.5,
            0.25,
            0,
        );
        assert!(!simple_wire_removal_frame_f32(&mut pixels, 4, 4, identity));
        assert_eq!(pixels, original);
    }

    #[test]
    fn band_weight_matches_the_hand_computed_formula() {
        // Horizontal line A=(0,4) B=(10,4): n=(0,1), s=row-4.
        let base = |thickness, slope| {
            grade(
                [0.0, 4.0],
                [10.0, 4.0],
                SimpleWireRemovalStyle::Fade,
                thickness,
                slope,
                0.25,
                0,
            )
        };
        // T=4 -> half=2; band rows s=-2..=2. Slope=0.5: r=1,.5,0,.5,1 -> w=0,1,1,1,0.
        let g = base(4.0, 0.5);
        assert_eq!(g.band_weight(3, 1), None);
        assert_eq!(g.band_weight(3, 2), Some(0.0));
        assert_eq!(g.band_weight(3, 3), Some(1.0));
        assert_eq!(g.band_weight(3, 4), Some(1.0));
        assert_eq!(g.band_weight(3, 5), Some(1.0));
        assert_eq!(g.band_weight(3, 6), Some(0.0));
        assert_eq!(g.band_weight(3, 7), None);
        // Slope=1: w=1-r.
        let g = base(4.0, 1.0);
        assert_eq!(g.band_weight(3, 3), Some(0.5));
        assert_eq!(g.band_weight(3, 4), Some(1.0));
        assert_eq!(g.band_weight(3, 5), Some(0.5));
        // Slope=0: full strength everywhere inside except the exact boundary r=1
        // (numerator is exactly zero there for every Slope).
        let g = base(4.0, 0.0);
        assert_eq!(g.band_weight(3, 2), Some(0.0));
        assert_eq!(g.band_weight(3, 3), Some(1.0));
        assert_eq!(g.band_weight(3, 6), Some(0.0));
        // T=2 default: rows s=-1,0,1 -> r=1,0,1 -> w=0,1,0. (Corrected formal
        // contract; the old "three rows all w=1" example was inconsistent.)
        let g = base(2.0, 0.5);
        assert_eq!(g.band_weight(3, 3), Some(0.0));
        assert_eq!(g.band_weight(3, 4), Some(1.0));
        assert_eq!(g.band_weight(3, 5), Some(0.0));
        assert_eq!(g.band_weight(3, 2), None);
        assert_eq!(g.band_weight(3, 6), None);
        // A tiny slope-epsilon floor: slope=1e-9 behaves like slope=0 in the
        // interior but still keeps the boundary at zero.
        let g = base(4.0, 1.0e-9);
        assert_eq!(g.band_weight(3, 3), Some(1.0));
        assert_eq!(g.band_weight(3, 2), Some(0.0));
    }

    #[test]
    fn band_is_a_closed_infinite_slab_not_a_capped_segment() {
        // Short vertical line at x=4; pixels far beyond point_a/point_b still in band.
        let g = grade(
            [4.0, 4.0],
            [4.0, 5.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            0.5,
            0.0,
            0,
        );
        assert_eq!(g.band_weight(4, 100), Some(1.0));
        assert_eq!(g.band_weight(4, 0), Some(1.0));
        assert_eq!(g.band_weight(3, 50), Some(1.0));
        assert_eq!(g.band_weight(2, 50), Some(0.0));
        assert_eq!(g.band_weight(1, 50), None);
        // Diagonal line A=(0,0) B=(10,10): n=(-1/sqrt2, 1/sqrt2); point (0,10)
        // has s=10/sqrt2 ~ 7.07 > T/2.
        let diagonal = grade(
            [0.0, 0.0],
            [10.0, 10.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            0.5,
            0.0,
            0,
        );
        assert_eq!(diagonal.band_weight(0, 10), None);
        assert_eq!(diagonal.band_weight(5, 5), Some(1.0));
    }

    #[test]
    fn fade_default_two_pixel_band_is_coverage_correct() {
        // T=2, Slope=.5, horizontal line at row 4: only the centre row has w=1;
        // rows 3 and 5 are on the closed boundary with w=0 and stay untouched.
        let g = grade(
            [0.0, 4.0],
            [10.0, 4.0],
            SimpleWireRemovalStyle::Fade,
            2.0,
            0.5,
            0.9,
            0,
        );
        let mut pixels = vec![[0.2, 0.4, 0.6, 1.0]; 11 * 9];
        pixels[4 * 11 + 2] = [0.8, 0.4, 0.2, 0.5];
        pixels[3 * 11 + 2] = [0.7, 0.3, 0.1, 0.5];
        pixels[5 * 11 + 2] = [0.1, 0.5, 0.9, 0.75];
        pixels[4 * 11 + 3] = [0.4, 0.2, 0.9, 0.0];
        let original = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut pixels, 11, 9, g));
        // Centre row full weight: transparent black everywhere, including
        // hidden RGB of alpha-0 pixels; Inert mirror_blend/frame_offset ignored.
        for column in 0..11 {
            assert_eq!(pixels[4 * 11 + column], [0.0; 4], "column {column}");
            assert_eq!(pixels[3 * 11 + column], original[3 * 11 + column]);
            assert_eq!(pixels[5 * 11 + column], original[5 * 11 + column]);
        }
        for row in [0, 1, 2, 6, 7, 8] {
            for column in 0..11 {
                assert_eq!(pixels[row * 11 + column], original[row * 11 + column]);
            }
        }
    }

    #[test]
    fn fade_partial_weight_preserves_straight_rgb_and_fades_alpha() {
        // T=4, Slope=1 -> rows s=-2..2 have w=0,.5,1,.5,0.
        let g = grade(
            [0.0, 4.0],
            [10.0, 4.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            1.0,
            0.0,
            0,
        );
        let mut pixels = vec![[0.0_f32, 0.0, 0.0, 1.0]; 11 * 9];
        pixels[3 * 11 + 1] = [0.8, 0.4, 0.2, 0.5]; // s=-1 -> w=.5
        pixels[4 * 11 + 1] = [0.8, 0.4, 0.2, 0.5]; // s=0  -> w=1
        pixels[5 * 11 + 1] = [0.8, 0.4, 0.2, 0.0]; // s=1  -> w=.5, hidden RGB
        pixels[2 * 11 + 1] = [0.9, 0.8, 0.7, 0.4]; // s=-2 -> w=0 untouched
        pixels[6 * 11 + 1] = [0.9, 0.8, 0.7, 0.4]; // s=2  -> w=0 untouched
        let original = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut pixels, 11, 9, g));
        let partial = pixels[3 * 11 + 1];
        close(partial, [0.8, 0.4, 0.2, 0.25], 1.0e-6);
        assert_eq!(partial[3], 0.25, "alpha_out = clamp(a) * (1 - w)");
        assert_eq!(pixels[4 * 11 + 1], [0.0; 4]);
        close(pixels[5 * 11 + 1], [0.0, 0.0, 0.0, 0.0], 1.0e-6);
        assert_eq!(pixels[2 * 11 + 1], original[2 * 11 + 1]);
        assert_eq!(pixels[6 * 11 + 1], original[6 * 11 + 1]);
        // Outside the band is bit-identical even for alpha-0 hidden RGB.
        pixels[0] = [9.0, 0.1, 0.3, 0.0];
        let mut outside = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut outside, 11, 9, g));
        assert_eq!(outside[0], [9.0, 0.1, 0.3, 0.0]);
    }

    #[test]
    fn fade_one_alpha_round_trip_is_accurate_for_fractional_coverage() {
        // Coverage-correct premultiply → fade → unpremultiply must preserve
        // straight RGB for every tested alpha and weight.
        // T=4, Slope=1, line at row 2: row 1 (s=-1) has w=.5.
        let g = grade(
            [0.0, 2.0],
            [8.0, 2.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            1.0,
            0.0,
            0,
        );
        for alpha in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            let mut pixels = vec![[0.0; 4]; 9 * 5];
            let partial_row = 9 + 4;
            let full_row = 2 * 9 + 4;
            pixels[partial_row] = [0.8, 0.4, 0.2, alpha];
            pixels[full_row] = [0.8, 0.4, 0.2, alpha];
            assert!(simple_wire_removal_frame_f32(&mut pixels, 9, 5, g));
            let actual = pixels[partial_row];
            close_f32(actual[3], alpha * 0.5, 1.0e-6);
            if actual[3] > 0.0 {
                close(actual, [0.8, 0.4, 0.2, alpha * 0.5], 1.0e-5);
            } else {
                assert_eq!(actual, [0.0; 4]);
            }
            assert_eq!(pixels[full_row], [0.0; 4], "full weight alpha {alpha}");
        }
    }

    #[test]
    fn displace_hand_computed_centre_row_averages_and_mirrors() {
        // Vertical line A=(6,0) B=(6,10): tang=(0,1), n=(-1,0), s=6-col.
        // T=4, Slope=0 -> cols 5,6,7 full weight (w=1); cols 4 and 8 boundary
        // weight 0; everything else outside. D = T+1 = 5.
        // Each column has a distinct opaque colour: col c -> [c/20, (c+1)/20, ...].
        let width = 13_usize;
        let height = 3_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        let colour = |column: usize| {
            [
                column as f32 / 20.0,
                (column as f32 + 1.0) / 20.0,
                1.0 - column as f32 / 20.0,
                1.0,
            ]
        };
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = colour(column);
            }
        }
        let original = pixels.clone();
        let g = grade(
            [6.0, 0.0],
            [6.0, 10.0],
            SimpleWireRemovalStyle::Displace,
            4.0,
            0.0,
            0.25,
            0,
        );
        assert_eq!(g.band_weight(5, 0), Some(1.0));
        assert_eq!(g.band_weight(6, 0), Some(1.0));
        assert_eq!(g.band_weight(7, 0), Some(1.0));
        assert_eq!(g.band_weight(4, 0), Some(0.0));
        assert_eq!(g.band_weight(8, 0), Some(0.0));
        assert_eq!(g.band_weight(3, 0), None);
        let mut out = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut out, width, height, g));
        let expected = |column: usize| {
            let cplus = colour(column - 5); // q+ = p + n*D = col - 5
            let cminus = colour(column + 5); // q- = col + 5
            let s = 6.0_f32 - column as f32;
            let mirror = if s >= 0.0 { cminus } else { cplus };
            let mut replace = [0.0_f32; 4];
            for channel in 0..4 {
                let base = 0.5 * (cplus[channel] + cminus[channel]);
                replace[channel] = base + (mirror[channel] - base) * 0.25;
            }
            replace
        };
        for row in 0..height {
            for column in 0..width {
                let index = row * width + column;
                if (5..=7).contains(&column) {
                    close(out[index], expected(column), 1.0e-6);
                    assert_ne!(out[index], original[index], "band pixel {column}");
                } else {
                    assert_eq!(out[index], original[index], "untouched pixel {column}");
                }
            }
        }
    }

    #[test]
    fn displace_mirror_blend_zero_one_and_centre_tie() {
        let width = 13_usize;
        let height = 1_usize;
        let mut pixels = vec![[0.0; 4]; width];
        for (column, pixel) in pixels.iter_mut().enumerate() {
            *pixel = [column as f32 / 16.0, 0.0, 0.0, 1.0];
        }
        let original = pixels.clone();
        // Same vertical line; col 5 has s=+1, col 6 s=0 (tie), col 7 s=-1.
        let make = |blend| {
            grade(
                [6.0, 0.0],
                [6.0, 10.0],
                SimpleWireRemovalStyle::Displace,
                4.0,
                0.0,
                blend,
                0,
            )
        };
        let mut average = original.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut average,
            width,
            height,
            make(0.0)
        ));
        // M=0: 0.5*(left tap + right tap) for every band pixel.
        for column in 5..=7 {
            let expected = 0.5 * (original[column - 5][0] + original[column + 5][0]);
            close_f32(average[column][0], expected, 1.0e-6);
        }
        // M=1: exact opposite-side clone.
        let mut mirror = original.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut mirror,
            width,
            height,
            make(1.0)
        ));
        // s>=0 -> c- (left side sample); s<0 -> c+ (right side sample).
        for column in 5..=6 {
            assert_eq!(
                mirror[column][0],
                original[column + 5][0],
                "col {column} left tap"
            );
        }
        assert_eq!(mirror[7][0], original[7 - 5][0], "col 7 right tap");
        // Default .25: 75% average + 25% mirror; centre tie uses c-.
        let mut blend = original.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut blend,
            width,
            height,
            make(0.25)
        ));
        for column in 5..=7 {
            let left = original[column - 5][0];
            let right = original[column + 5][0];
            let base = 0.5 * (left + right);
            // s = 6 - column: s>=0 (including the s==0 tie) picks c- = right tap;
            // s<0 picks c+ = left tap.
            let target = if column <= 6 { right } else { left };
            close_f32(blend[column][0], base + (target - base) * 0.25, 1.0e-6);
        }
        // Centre row 0: the tie at s == 0 picks c- for M=1.
        assert_eq!(mirror[6][0], original[11][0]);
    }

    #[test]
    fn displace_taps_stay_outside_the_slab_for_band_extremes() {
        // Axis-aligned slab: tap point s is exactly s ± (T+1), strictly beyond T/2.
        for thickness in [0.5_f32, 2.0, 9.0, 100.0] {
            let _g = grade(
                [0.0, 4.0],
                [10.0, 4.0],
                SimpleWireRemovalStyle::Displace,
                thickness,
                0.5,
                0.25,
                0,
            );
            let half = f64::from(thickness) * 0.5;
            for s in [-half, 0.0, half] {
                assert!(s + f64::from(thickness) + 1.0 > half);
                assert!(s - (f64::from(thickness) + 1.0) < -half);
            }
        }
        // Diagonal slab: the tap coordinate must not land in the band; verify
        // with the grade's own band weight at the displaced pixel centre.
        let g = grade(
            [0.0, 0.0],
            [10.0, 10.0],
            SimpleWireRemovalStyle::Displace,
            4.0,
            0.5,
            0.25,
            0,
        );
        let (_, normal) = g.unit_frame().expect("frame");
        let d = f64::from(g.thickness()) + 1.0;
        for (column, row) in [(3_usize, 3_usize), (5, 5), (7, 7)] {
            for sign in [1.0_f64, -1.0] {
                let probe_col = column as f64 + sign * normal[0] * d;
                let probe_row = row as f64 + sign * normal[1] * d;
                // s at the displaced pixel (treat fractional coordinates by its
                // signed-band coordinate directly): |s| = |s0 ± d| > T/2.
                let s0 = (column as f64 - 0.0) * normal[0] + (row as f64) * normal[1];
                let s_tap = (probe_col) * normal[0] + (probe_row) * normal[1];
                assert!((s_tap - (s0 + sign * d)).abs() < 1.0e-9);
                assert!(s_tap.abs() > f64::from(g.thickness()) * 0.5);
            }
        }
    }

    #[test]
    fn displace_edge_clamps_bilinear_taps_without_wrapping() {
        // Vertical line at col=1, T=2, Slope=0.5: only col=1 has w=1. D=3 so
        // both taps clamp far outside the frame; the border row/column colour
        // repeats and never wraps to the opposite edge.
        let width = 4_usize;
        let height = 3_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = [(column * 10 + row) as f32 / 100.0, 0.1, 0.2, 1.0];
            }
        }
        let g = grade(
            [1.0, 0.0],
            [1.0, 10.0],
            SimpleWireRemovalStyle::Displace,
            2.0,
            0.5,
            0.0,
            0,
        );
        let original = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut pixels, width, height, g));
        // Col 1: s=0 -> w=1; D=3; normal=(-1,0): q+ = (col-3,row) = (-2,row)
        // clamps to col 0; q- = (col+3,row) = (4,row) clamps to col 3.
        for row in 0..height {
            let left = original[row * width];
            let right = original[row * width + 3];
            // n=(-1,0) -> q+ left, q- right. For s=0 tie picks c- = right tap.
            let mut expected = [0.0_f32; 4];
            for channel in 0..4 {
                expected[channel] = 0.5 * (left[channel] + right[channel]);
            }
            close(pixels[row * width + 1], expected, 1.0e-6);
        }
        for row in 0..height {
            for column in [0, 2, 3] {
                assert_eq!(pixels[row * width + column], original[row * width + column]);
            }
        }
        // bilinear sampling itself uses clamped edge coordinates; no NaN.
        assert!(pixels.iter().all(|pixel| pixel.iter().all(|value| value.is_finite())));
    }

    #[test]
    fn displace_horizontal_uses_only_left_and_right_taps() {
        // Vertical line at col=6, T=4, Slope=0, D=5: cols 5,6,7 full weight.
        // For col 7 (s=-1): mirror=c+ = right tap at col+5 = 12; base uses
        // left tap col 2 and right tap col 12.
        let width = 13_usize;
        let height = 2_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = [
                    column as f32 / 16.0,
                    row as f32 * 0.25,
                    1.0 - column as f32 / 16.0,
                    1.0,
                ];
            }
        }
        let original = pixels.clone();
        let g = grade(
            [6.0, 0.0],
            [6.0, 10.0],
            SimpleWireRemovalStyle::DisplaceHorizontal,
            4.0,
            0.0,
            0.0,
            0,
        );
        assert!(simple_wire_removal_frame_f32(&mut pixels, width, height, g));
        for row in 0..height {
            for column in 5..=7 {
                let left = original[row * width + column - 5];
                let right = original[row * width + column + 5];
                let mut expected = [0.0_f32; 4];
                for channel in 0..4 {
                    expected[channel] = 0.5 * (left[channel] + right[channel]);
                }
                close(pixels[row * width + column], expected, 1.0e-6);
            }
            for column in [0, 1, 2, 3, 4, 8, 9, 10, 11, 12] {
                assert_eq!(pixels[row * width + column], original[row * width + column]);
            }
        }
    }

    #[test]
    fn displace_horizontal_horizontal_line_samples_its_own_band() {
        // Horizontal line at rows 3..=5 (T=4, Slope=0 => full rows 4 only? use
        // T=6, half=3: rows 3..=6 band; slope=0 -> interior full, boundaries 0).
        // Simpler: T=6, line row 4, half=3: band rows 1..=7; r=1 at s=±3 -> w=0;
        // rows 2..=6 full weight. D=7. Horizontal taps stay in the same row,
        // which is a band row: the snapshot guarantees each output reads the
        // original pixel, not an earlier rewrite.
        let width = 24_usize;
        let height = 9_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = [column as f32 / 32.0, row as f32 / 16.0, 0.5, 1.0];
            }
        }
        let original = pixels.clone();
        let g = grade(
            [0.0, 4.0],
            [20.0, 4.0],
            SimpleWireRemovalStyle::DisplaceHorizontal,
            6.0,
            0.0,
            1.0,
            0,
        );
        assert_eq!(g.band_weight(0, 2), Some(1.0));
        assert_eq!(g.band_weight(0, 1), Some(0.0));
        assert!(simple_wire_removal_frame_f32(&mut pixels, width, height, g));
        // M=1, w=1: rows 2..=6, s>=0 (row<=4) -> c- = left tap; row>4 -> c+ = right tap.
        for row in 2..=6 {
            for column in 0..width {
                // s = row - 4: rows 2/3 (s<0) mirror to c+ = right tap (clamped
                // at the right border); rows 4/5/6 (s>=0, tie at 4) mirror to
                // c- = left tap (clamped at the left border). Each tap reads the
                // original premultiplied snapshot, never an earlier rewrite.
                let expected = if row <= 3 {
                    original[row * width + (column + 7).min(width - 1)]
                } else {
                    original[row * width + column.saturating_sub(7)]
                };
                assert_eq!(
                    pixels[row * width + column],
                    expected,
                    "row {row} col {column}: horizontal taps must read the original band snapshot"
                );
            }
        }
        // Row 1 and row 7 (s=±3, r=1) stay untouched; outside stays untouched.
        for row in [0, 1, 7, 8] {
            for column in 0..width {
                assert_eq!(pixels[row * width + column], original[row * width + column]);
            }
        }
    }

    #[test]
    fn frame_offset_hand_computed_same_position_mix_and_full_copy() {
        // Horizontal line at row 4, T=4, Slope=1 -> w=.5 rows 3 and 5, w=1 row 4.
        let width = 7_usize;
        let height = 9_usize;
        let current_pixel = [0.8_f32, 0.4, 0.2, 0.5];
        let neighbor_pixel = [0.2_f32, 0.6, 0.9, 0.75];
        let mut current = vec![[0.0_f32, 0.0, 0.0, 1.0]; width * height];
        let mut neighbor = vec![[0.0_f32, 0.0, 0.0, 0.0]; width * height];
        for row in 0..height {
            for column in 0..width {
                current[row * width + column] = [0.0, 0.0, 0.0, 1.0];
                neighbor[row * width + column] = [0.0, 0.0, 0.0, 0.0];
            }
        }
        for column in 0..width {
            current[3 * width + column] = current_pixel;
            current[4 * width + column] = current_pixel;
            current[5 * width + column] = current_pixel;
            neighbor[3 * width + column] = neighbor_pixel;
            neighbor[4 * width + column] = neighbor_pixel;
            neighbor[5 * width + column] = neighbor_pixel;
        }
        let original = current.clone();
        let g = grade(
            [0.0, 4.0],
            [10.0, 4.0],
            SimpleWireRemovalStyle::FrameOffset,
            4.0,
            1.0,
            0.0,
            3,
        );
        assert!(simple_wire_removal_frame_offset_f32(
            &mut current,
            &neighbor,
            width,
            height,
            &g
        ));
        for column in 0..width {
            // w=1 row 4 copies the neighbour straight pixel bit-for-bit.
            assert_eq!(current[4 * width + column], neighbor_pixel);
            // w=.5 rows 3 and 5 mix premultiplied coverage.
            let cur = premultiplied(current_pixel);
            let nei = premultiplied(neighbor_pixel);
            let mut mixed = [0.0_f32; 4];
            for channel in 0..4 {
                mixed[channel] = cur[channel] + (nei[channel] - cur[channel]) * 0.5;
            }
            let expected = straight_sample(mixed);
            close(current[3 * width + column], expected, 1.0e-6);
            close(current[5 * width + column], expected, 1.0e-6);
        }
        for row in [0, 1, 2, 6, 7, 8] {
            for column in 0..width {
                assert_eq!(
                    current[row * width + column],
                    original[row * width + column],
                    "row {row} col {column} must be untouched"
                );
            }
        }
    }

    #[test]
    fn frame_offset_is_same_position_and_never_displaces_spatially() {
        // A vertical line band (cols 5..=7) must read the neighbour at the same
        // column, not an offset tap; distinct columns prove this.
        let width = 13_usize;
        let height = 1_usize;
        let mut current = vec![RED; width];
        let mut neighbor = vec![[0.0; 4]; width];
        for (column, pixel) in neighbor.iter_mut().enumerate() {
            *pixel = [column as f32 / 16.0, 0.25, 0.5, 1.0];
        }
        let g = grade(
            [6.0, 0.0],
            [6.0, 10.0],
            SimpleWireRemovalStyle::FrameOffset,
            4.0,
            0.0,
            0.9,
            0,
        );
        assert!(simple_wire_removal_frame_offset_f32(
            &mut current,
            &neighbor,
            width,
            height,
            &g
        ));
        for column in 5..=7 {
            assert_eq!(
                current[column], neighbor[column],
                "same-position copy at col {column}"
            );
        }
        for column in [0, 1, 2, 3, 4, 8, 9, 10, 11, 12] {
            assert_eq!(current[column], RED);
        }
    }

    #[test]
    fn frame_offset_kernel_is_identity_for_degenerate_grades_and_other_styles() {
        let current = vec![[0.3_f32, 0.2, 0.1, 0.5]; 9];
        let neighbor = vec![[0.9_f32, 0.8, 0.7, 1.0]; 9];
        let original = current.clone();
        for (style, thickness, a, b) in [
            (
                SimpleWireRemovalStyle::FrameOffset,
                0.0,
                [0.0, 0.0],
                [0.0, 5.0],
            ),
            (
                SimpleWireRemovalStyle::FrameOffset,
                4.0,
                [2.0, 2.0],
                [2.0, 2.0],
            ),
            (SimpleWireRemovalStyle::Fade, 4.0, [0.0, 0.0], [0.0, 5.0]),
            (
                SimpleWireRemovalStyle::Displace,
                4.0,
                [0.0, 0.0],
                [0.0, 5.0],
            ),
        ] {
            let g = grade(a, b, style, thickness, 0.5, 0.25, 0);
            let mut pixels = original.clone();
            assert!(!simple_wire_removal_frame_offset_f32(
                &mut pixels,
                &neighbor,
                3,
                3,
                &g
            ));
            assert_eq!(pixels, original);
        }
    }

    #[test]
    fn spatial_kernel_refuses_frame_offset_and_temporal_kernel_refuses_spatial() {
        let mut pixels = vec![RED; 9];
        let g = grade(
            [0.0, 1.0],
            [3.0, 1.0],
            SimpleWireRemovalStyle::FrameOffset,
            2.0,
            0.5,
            0.25,
            5,
        );
        assert!(!simple_wire_removal_frame_f32(&mut pixels, 3, 3, g));
        assert_eq!(pixels, vec![RED; 9]);
        let mut current = vec![RED; 9];
        let neighbor = vec![BLUE; 9];
        let g = grade(
            [0.0, 1.0],
            [3.0, 1.0],
            SimpleWireRemovalStyle::Displace,
            2.0,
            0.5,
            0.0,
            0,
        );
        assert!(!simple_wire_removal_frame_offset_f32(
            &mut current,
            &neighbor,
            3,
            3,
            &g
        ));
        assert_eq!(current, vec![RED; 9]);
    }

    #[test]
    fn frame_offset_preserves_hidden_rgb_and_uses_canonical_zero_coverage() {
        // Row 4 w=1: neighbour has alpha 0 with hidden RGB -> copied bit-for-bit.
        let current0 = [0.7_f32, 0.2, 0.1, 0.6];
        let hidden = [0.9_f32, 0.8, 0.7, 0.0];
        let mut current = vec![current0; 9 * 3];
        let mut neighbor = vec![[0.0; 4]; 9 * 3];
        for column in 0..9 {
            neighbor[9 + column] = if column < 3 {
                hidden
            } else {
                [0.1 * column as f32, 0.2, 0.3, 0.5]
            };
        }
        neighbor[13] = hidden;
        let g = grade(
            [0.0, 1.0],
            [8.0, 1.0],
            SimpleWireRemovalStyle::FrameOffset,
            2.0,
            0.5,
            0.0,
            0,
        );
        // T=2, Slope=.5: only row 1 (s=0) full weight; rows 0 and 2 boundary w=0.
        assert!(simple_wire_removal_frame_offset_f32(
            &mut current,
            &neighbor,
            9,
            3,
            &g
        ));
        // row 1, col 4 -> hidden neighbour copied bit-for-bit.
        assert_eq!(current[13], hidden);
        // rows 0 and 2 stay current0.
        for column in 0..9 {
            assert_eq!(current[column], current0);
            assert_eq!(current[2 * 9 + column], current0);
        }
    }

    #[test]
    fn controlled_errors_report_extent_mismatch_and_cancel_before_writes() {
        let g = grade(
            [0.0, 1.0],
            [8.0, 1.0],
            SimpleWireRemovalStyle::Displace,
            4.0,
            0.0,
            0.25,
            0,
        );
        let mut pixels = vec![[0.3_f32, 0.4, 0.5, 0.75]; 8];
        let original = pixels.clone();
        let mut checkpoint = || Ok::<(), u32>(());
        assert_eq!(
            apply_simple_wire_removal_f32_controlled(&mut pixels, 3, 3, g, &mut checkpoint),
            Err(SimpleWireRemovalControlledError::ExtentMismatch { expected: 9, actual: 8 })
        );
        assert_eq!(pixels, original);

        // Cancellation at checkpoint 1 (entry) and checkpoint 2 (after snapshot)
        // must both return the marker error before any write.
        for cancel_at in 1..=2_u32 {
            let mut cancelled = original.clone();
            let mut calls = 0_u32;
            let mut checkpoint = || {
                calls += 1;
                if calls == cancel_at {
                    Err(calls)
                } else {
                    Ok(())
                }
            };
            let result =
                apply_simple_wire_removal_f32_controlled(&mut cancelled, 2, 4, g, &mut checkpoint);
            assert_eq!(
                result,
                Err(SimpleWireRemovalControlledError::Checkpoint(cancel_at)),
                "cancel at checkpoint {cancel_at}"
            );
            assert_eq!(calls, cancel_at);
            assert_eq!(
                cancelled, original,
                "cancel at checkpoint {cancel_at} wrote nothing"
            );
        }

        // Fade has only its entry checkpoint.
        let fade = grade(
            [0.0, 1.0],
            [8.0, 1.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            0.0,
            0.0,
            0,
        );
        let mut cancelled = original.clone();
        let mut calls = 0_u32;
        let mut checkpoint = || {
            calls += 1;
            Err::<(), u32>(7)
        };
        assert_eq!(
            apply_simple_wire_removal_f32_controlled(&mut cancelled, 2, 4, fade, &mut checkpoint),
            Err(SimpleWireRemovalControlledError::Checkpoint(7))
        );
        assert_eq!(calls, 1);
        assert_eq!(cancelled, original);
        assert!(
            SimpleWireRemovalControlledError::<u32>::ExtentMismatch { expected: 1, actual: 2 }
                .to_string()
                .contains("mismatch")
        );
        assert!(SimpleWireRemovalControlledError::<u32>::Checkpoint(3)
            .to_string()
            .contains("checkpoint"));
    }

    #[test]
    fn frame_offset_controlled_errors_cover_both_rasters_and_cancellation() {
        let g = grade(
            [0.0, 1.0],
            [8.0, 1.0],
            SimpleWireRemovalStyle::FrameOffset,
            4.0,
            0.0,
            0.0,
            0,
        );
        let original = vec![[0.2_f32, 0.3, 0.4, 0.5]; 9];
        let mut current = original[..8].to_vec();
        let neighbor = vec![[0.9_f32, 0.8, 0.7, 1.0]; 9];
        let mut checkpoint = || Ok::<(), u32>(());
        assert_eq!(
            apply_simple_wire_removal_frame_offset_f32_controlled(
                &mut current,
                &neighbor,
                3,
                3,
                &g,
                &mut checkpoint
            ),
            Err(SimpleWireRemovalControlledError::ExtentMismatch { expected: 9, actual: 8 })
        );
        assert_eq!(current, original[..8]);
        let neighbor_short = vec![[0.9_f32, 0.8, 0.7, 1.0]; 8];
        let mut current_full = original.clone();
        assert_eq!(
            apply_simple_wire_removal_frame_offset_f32_controlled(
                &mut current_full,
                &neighbor_short,
                3,
                3,
                &g,
                &mut checkpoint
            ),
            Err(SimpleWireRemovalControlledError::ExtentMismatch { expected: 9, actual: 8 })
        );
        assert_eq!(current_full, original);
        let good_neighbor = vec![[0.9_f32, 0.8, 0.7, 1.0]; 9];
        let mut cancelled = original.clone();
        let mut calls = 0_u32;
        let mut checkpoint = || {
            calls += 1;
            Err::<(), u32>(9)
        };
        assert_eq!(
            apply_simple_wire_removal_frame_offset_f32_controlled(
                &mut cancelled,
                &good_neighbor,
                3,
                3,
                &g,
                &mut checkpoint
            ),
            Err(SimpleWireRemovalControlledError::Checkpoint(9))
        );
        assert_eq!(calls, 1);
        assert_eq!(cancelled, original);
    }

    #[test]
    fn parallel_rows_match_a_serial_reference_bit_for_bit() {
        // 96 rows exercises the multi-worker row-band path (>= 8 rows/worker).
        let width = 96_usize;
        let height = 96_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                let value = 0.01 * ((column * 7 + row * 3) % 89) as f32;
                pixels[row * width + column] = [
                    value,
                    1.0 - value * 0.5,
                    value * 0.25,
                    if (column + row) % 5 == 0 { 0.5 } else { 1.0 },
                ];
            }
        }
        let g = grade(
            [3.0, 91.0],
            [92.0, 5.0],
            SimpleWireRemovalStyle::Displace,
            12.0,
            0.8,
            0.25,
            0,
        );
        let original = pixels.clone();
        let mut parallel = pixels.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut parallel,
            width,
            height,
            g
        ));

        // Serial reference: snapshot the premultiplied source, then apply the
        // same public formula one pixel at a time.
        let source: Vec<[f32; 4]> = original.iter().copied().map(premultiplied).collect();
        let (_, normal) = g.unit_frame().expect("frame");
        let mut serial = original.clone();
        for row in 0..height {
            for column in 0..width {
                let Some((signed, weight)) = g.band_geometry(column, row, normal) else {
                    continue;
                };
                if let Some(replacement) = displace_pixel_at(
                    &g,
                    &source,
                    width,
                    height,
                    column,
                    row,
                    signed,
                    weight,
                    normal,
                    false,
                    serial[row * width + column],
                ) {
                    serial[row * width + column] = replacement;
                }
            }
        }
        assert_eq!(parallel, serial);
        // Fade serial reference.
        let fade = grade(
            [3.0, 91.0],
            [92.0, 5.0],
            SimpleWireRemovalStyle::Fade,
            12.0,
            0.8,
            0.0,
            0,
        );
        let mut parallel = original.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut parallel,
            width,
            height,
            fade
        ));
        let mut serial = original.clone();
        for row in 0..height {
            for column in 0..width {
                let Some((_, weight)) = fade.band_geometry(column, row, normal) else {
                    continue;
                };
                if let Some(replacement) = fade_pixel(serial[row * width + column], weight) {
                    serial[row * width + column] = replacement;
                }
            }
        }
        assert_eq!(parallel, serial);
    }

    #[test]
    fn spatial_kernels_leave_alpha_zero_outside_bit_identical_and_never_round_trip() {
        // Half-transparent and alpha-0 outside pixels must keep exact bits (no
        // whole-frame premultiply/unpremultiply round trip).
        let width = 9_usize;
        let height = 9_usize;
        let mut pixels = vec![[0.0; 4]; width * height];
        for row in 0..height {
            for column in 0..width {
                pixels[row * width + column] = if (row + column) % 2 == 0 {
                    [0.123_456_79, 0.876_543_2, 0.5, 0.5]
                } else {
                    [9.0, -3.0, 0.333_333_34, 0.0]
                };
            }
        }
        // Fade with a band that covers only rows 3..=5; T=6, Slope=0 gives
        // interior rows 4..=6? Use a slope=0 T=4 band centred row 4: rows 3..=5
        // with w=1 at 4 and 0 at 3/5. Outside rows must be untouched.
        let fade = grade(
            [0.0, 4.0],
            [8.0, 4.0],
            SimpleWireRemovalStyle::Fade,
            4.0,
            0.0,
            0.0,
            0,
        );
        let mut out = pixels.clone();
        assert!(simple_wire_removal_frame_f32(&mut out, width, height, fade));
        for row in [0, 1, 2, 6, 7, 8] {
            for column in 0..width {
                assert_eq!(out[row * width + column], pixels[row * width + column]);
            }
        }
        // Displace with band rows 3..=5 (T=4, Slope=0, boundary rows 3/5 w=0,
        // row 4 w=1). Outside rows bit-identical.
        let displace = grade(
            [0.0, 4.0],
            [8.0, 4.0],
            SimpleWireRemovalStyle::Displace,
            4.0,
            0.0,
            0.25,
            0,
        );
        let mut out = pixels.clone();
        assert!(simple_wire_removal_frame_f32(
            &mut out, width, height, displace
        ));
        for row in [0, 1, 2, 6, 7, 8] {
            for column in 0..width {
                assert_eq!(out[row * width + column], pixels[row * width + column]);
            }
        }
    }

    fn frame_context(
        fps: Rational,
        start: TimelineTime,
        duration: TimelineTime,
    ) -> EffectFrameContext {
        EffectFrameContext::new(
            fps,
            EffectProjectGeometry::new(9, 5, SampleAspectRatio::SQUARE).expect("geometry"),
            TimelineTimeRange::new(start, duration).expect("range"),
        )
        .expect("frame context")
    }

    #[test]
    fn frame_offset_shift_handles_positive_negative_zero_and_clamped_edges() {
        // 25 fps, 6 frames: R.start=0, frames 0..=5.
        let frame = frame_context(
            Rational::FPS_25,
            TimelineTime::ZERO,
            TimelineTime::new(6, 25).unwrap(),
        );
        let t = |n| TimelineTime::new(n, 25).expect("time");
        assert_eq!(
            frame_offset_shift(frame, t(2), 0).unwrap(),
            TimelineTime::ZERO
        );
        assert_eq!(frame_offset_shift(frame, t(2), 5).unwrap(), t(3));
        assert_eq!(frame_offset_shift(frame, t(3), 2).unwrap(), t(2));
        assert_eq!(
            frame_offset_shift(frame, t(2), -2).unwrap(),
            t(0).checked_sub(t(2)).unwrap()
        );
        // First frame negative and last frame positive clamp to the current frame.
        assert_eq!(
            frame_offset_shift(frame, t(0), -5).unwrap(),
            TimelineTime::ZERO
        );
        assert_eq!(
            frame_offset_shift(frame, t(5), 5).unwrap(),
            TimelineTime::ZERO
        );
        // Frames just inside an edge hold the first/last frame.
        assert_eq!(
            frame_offset_shift(frame, t(1), -5).unwrap(),
            t(0).checked_sub(t(1)).unwrap()
        );
        assert_eq!(frame_offset_shift(frame, t(4), 5).unwrap(), t(1));
        // Full-range offsets at middle frame.
        assert_eq!(frame_offset_shift(frame, t(3), 120).unwrap(), t(2));
        assert_eq!(
            frame_offset_shift(frame, t(3), -120).unwrap(),
            t(0).checked_sub(t(3)).unwrap()
        );
        // Out of range output times fail closed.
        assert_eq!(
            frame_offset_shift(frame, t(6), 1),
            Err(SimpleWireRemovalTimingError::OutOfRange)
        );
        assert_eq!(
            frame_offset_shift(frame, TimelineTime::new(-1, 25).unwrap(), 1),
            Err(SimpleWireRemovalTimingError::OutOfRange)
        );
    }

    #[test]
    fn frame_offset_shift_is_exact_for_ntsc_rates_and_subframes() {
        // 29.97 = 30000/1001, 23.976 = 24000/1001, 60 and 24 fps.
        for fps in [
            Rational::new(24, 1),
            Rational::new(25, 1),
            Rational::new(60, 1),
            Rational::new(30_000, 1001),
            Rational::new(24_000, 1001),
        ] {
            let frame_duration = TimelineTime::new(fps.den, fps.num).unwrap();
            let duration = frame_duration.checked_add(TimelineTime::new(1, 1).unwrap()).unwrap();
            let start = TimelineTime::new(7, 2).unwrap();
            let frame = frame_context(fps, start, duration);
            let now = start
                .checked_add(
                    frame_duration.checked_add(TimelineTime::new(1, fps.num * 2).unwrap()).unwrap(),
                )
                .unwrap();
            let shift = frame_offset_shift(frame, now, 2).unwrap();
            assert!(shift > TimelineTime::ZERO, "fps {fps:?}");
            let target = now.checked_add(shift).unwrap();
            let delta = target.checked_sub(start).unwrap();
            let now_delta = now.checked_sub(start).unwrap();
            let now_frames = now_delta.to_frame_position(fps, FrameRounding::Floor).unwrap().frame;
            let target_frames = delta.to_frame_position(fps, FrameRounding::Floor).unwrap().frame;
            assert_eq!(target_frames, now_frames + 2, "fps {fps:?}");
            // Round-trip exact: target is on the owner-anchored frame grid.
            let grid = TimelineTime::from_frame_position(FramePosition::new(
                target_frames,
                Rational::new(fps.den, fps.num),
            ))
            .unwrap()
            .checked_add(start)
            .unwrap();
            assert_eq!(target, grid);
        }
    }

    #[test]
    fn frame_offset_shift_anchors_mid_frame_clip_start_at_zero_and_short_clips_are_identity() {
        // Owner starts between grid frames; alpha still anchors at R.start.
        let fps = Rational::new(25, 1);
        let start = TimelineTime::new(3, 10).unwrap();
        let duration = TimelineTime::new(5, 25).unwrap();
        let frame = frame_context(fps, start, duration);
        let t = start.checked_add(TimelineTime::new(1, 25).unwrap()).unwrap();
        // Frame 1 + offset 2 -> frame 3 -> target_time = start + 3/25.
        let shift = frame_offset_shift(frame, t, 2).unwrap();
        let target = t.checked_add(shift).unwrap();
        assert_eq!(
            target,
            start.checked_add(TimelineTime::new(3, 25).unwrap()).unwrap()
        );
        // Duration < 1 frame: last=0, every offset is identity.
        let short = frame_context(fps, start, TimelineTime::new(1, 100).unwrap());
        for offset in [-120, -1, 0, 1, 120] {
            assert_eq!(
                frame_offset_shift(short, start, offset).unwrap(),
                TimelineTime::ZERO,
                "short clip offset {offset}"
            );
        }
    }

    #[test]
    fn frame_offset_shift_negative_holds_last_frame_and_subframe_rounds_to_target_grid() {
        let fps = Rational::FPS_25;
        let frame = frame_context(fps, TimelineTime::ZERO, TimelineTime::new(5, 25).unwrap());
        // Sub-frame t = 1.4 frames; offset 1 -> frame 2.
        let t = TimelineTime::new(14, 250).unwrap();
        let shift = frame_offset_shift(frame, t, 1).unwrap();
        assert_eq!(
            t.checked_add(shift).unwrap(),
            TimelineTime::new(2, 25).unwrap(),
            "target is frame 2's grid instant"
        );
        // Sub-frame t at last frame with positive offset clamps to current frame.
        let last_sub = TimelineTime::new(49, 250).unwrap();
        assert_eq!(
            frame_offset_shift(frame, last_sub, 5).unwrap(),
            TimelineTime::ZERO
        );
        // Sub-frame t at last frame with negative offset goes back exactly.
        let shift = frame_offset_shift(frame, last_sub, -1).unwrap();
        assert_eq!(
            last_sub.checked_add(shift).unwrap(),
            TimelineTime::new(3, 25).unwrap()
        );
        // First frame + subframe with negative offset clamps to current frame.
        let first_sub = TimelineTime::new(1, 50).unwrap();
        assert_eq!(
            frame_offset_shift(frame, first_sub, -1).unwrap(),
            TimelineTime::ZERO
        );
    }

    #[test]
    fn fingerprint_changes_only_for_semantically_active_controls_and_canonicalises_negative_zero() {
        let base = grade(
            [10.0, 20.0],
            [30.0, 40.0],
            SimpleWireRemovalStyle::Displace,
            5.0,
            0.5,
            0.25,
            7,
        );
        let fp = base.semantic_fingerprint(None);
        assert_eq!(fp, base.semantic_fingerprint(None), "deterministic");
        // Changed active controls always change the fingerprint.
        for variant in [
            grade(
                [11.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.5,
                0.25,
                7,
            ),
            grade(
                [10.0, 20.0],
                [31.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.5,
                0.25,
                7,
            ),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.5,
                0.5,
                0.25,
                7,
            ),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.6,
                0.25,
                7,
            ),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.5,
                0.26,
                7,
            ),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Fade,
                5.0,
                0.5,
                0.25,
                7,
            ),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::DisplaceHorizontal,
                5.0,
                0.5,
                0.25,
                7,
            ),
        ] {
            assert_ne!(variant.semantic_fingerprint(None), fp);
        }
        // Inert controls for Displace/Fade do not change the fingerprint.
        assert_eq!(
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.5,
                0.25,
                7
            )
            .semantic_fingerprint(None),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Displace,
                5.0,
                0.5,
                0.25,
                120
            )
            .semantic_fingerprint(None)
        );
        assert_eq!(
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Fade,
                5.0,
                0.5,
                0.25,
                7
            )
            .semantic_fingerprint(None),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::Fade,
                5.0,
                0.5,
                0.9,
                -120
            )
            .semantic_fingerprint(None)
        );
        // Frame Offset: authored integer + exact shift are both active; mirror
        // blend (validated but inert) is not.
        let frame_a = grade(
            [10.0, 20.0],
            [30.0, 40.0],
            SimpleWireRemovalStyle::FrameOffset,
            5.0,
            0.5,
            0.25,
            7,
        );
        let frame_b = grade(
            [10.0, 20.0],
            [30.0, 40.0],
            SimpleWireRemovalStyle::FrameOffset,
            5.0,
            0.5,
            0.9,
            7,
        );
        assert_eq!(
            frame_a.semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap())),
            frame_b.semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap()))
        );
        assert_ne!(
            frame_a.semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap())),
            frame_a.semantic_fingerprint(Some(TimelineTime::ZERO))
        );
        assert_ne!(
            frame_a.semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap())),
            frame_a.semantic_fingerprint(Some(TimelineTime::new(1, 25).unwrap()))
        );
        assert_ne!(
            frame_a.semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap())),
            grade(
                [10.0, 20.0],
                [30.0, 40.0],
                SimpleWireRemovalStyle::FrameOffset,
                5.0,
                0.5,
                0.25,
                8
            )
            .semantic_fingerprint(Some(TimelineTime::new(-1, 25).unwrap()))
        );
        // Positive zero and negative zero are one identity for slope (and the
        // other hashed floats too).
        let zero = grade(
            [10.0, 20.0],
            [30.0, 40.0],
            SimpleWireRemovalStyle::Displace,
            5.0,
            0.0,
            0.0,
            0,
        );
        let negative_zero = grade(
            [10.0, 20.0],
            [30.0, 40.0],
            SimpleWireRemovalStyle::Displace,
            5.0,
            -0.0,
            -0.0,
            0,
        );
        assert_eq!(
            zero.semantic_fingerprint(None),
            negative_zero.semantic_fingerprint(None)
        );
    }

    #[test]
    fn frame_shift_invariant_requires_presence_exactly_for_frame_offset_style() {
        let frame_style = grade(
            [0.0, 0.0],
            [10.0, 0.0],
            SimpleWireRemovalStyle::FrameOffset,
            2.0,
            0.5,
            0.25,
            5,
        );
        assert!(frame_style.validate_frame_shift(Some(TimelineTime::ZERO)).is_ok());
        assert!(frame_style.validate_frame_shift(Some(TimelineTime::ONE)).is_ok());
        assert_eq!(
            frame_style.validate_frame_shift(None),
            Err(SimpleWireRemovalError::FrameShift)
        );
        for style in [
            SimpleWireRemovalStyle::Fade,
            SimpleWireRemovalStyle::Displace,
            SimpleWireRemovalStyle::DisplaceHorizontal,
        ] {
            let spatial = grade([0.0, 0.0], [10.0, 0.0], style, 2.0, 0.5, 0.25, 5);
            assert!(spatial.validate_frame_shift(None).is_ok());
            assert_eq!(
                spatial.validate_frame_shift(Some(TimelineTime::ZERO)),
                Err(SimpleWireRemovalError::FrameShift)
            );
        }
    }
}
