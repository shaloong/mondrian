//! First-frame colour stabilisation and shared device sampling controls.
//!
//! The operator holds a frame's coverage-weighted colour samples at up to three
//! points (black, midpoint and white) steady against one reference frame. It is
//! stateless: both the current and the reference statistics are measured inside
//! this call, and the resulting color map is applied to every eligible pixel.
//!
//! Sampling follows a clamped square window in raster pixels with coverage
//! weights `clamp(alpha, 0, 1)`. The reference frame is supplied by the temporal
//! executor; when it is absent the current frame is sampled as its own
//! reference. A zero reference offset is always a bit-identical identity.
//!
//! Any missing or degenerate anchor leaves the whole frame untouched: this
//! operator never applies a partial or weakened correction. Per-pixel alpha is
//! preserved, and pixels with `alpha <= 0`, non-finite alpha or non-finite RGB
//! are neither sampled nor rewritten.

use mondrian_core::TimelineTime;

/// Inclusive lower bound of the authored sample radius, in pixels.
pub const DEFLICKER_MIN_SAMPLE_SIZE: f32 = 1.0;
/// Inclusive upper bound of the authored sample radius, in pixels.
pub const DEFLICKER_MAX_SAMPLE_SIZE: f32 = 50.0;
/// Default authored sample radius, in pixels.
pub const DEFLICKER_DEFAULT_SAMPLE_SIZE: f32 = 3.0;
/// Largest accepted authored sample coordinate magnitude, in pixels.
pub const DEFLICKER_MAX_COORDINATE: f32 = 1_000_000.0;
/// Default authored black-point centre, in raster pixels.
pub const DEFLICKER_DEFAULT_BLACK_POINT: [f32; 2] = [51.2, 128.0];
/// Default authored midpoint centre, in raster pixels.
pub const DEFLICKER_DEFAULT_MIDPOINT: [f32; 2] = [128.0, 128.0];
/// Default authored white-point centre, in raster pixels.
pub const DEFLICKER_DEFAULT_WHITE_POINT: [f32; 2] = [204.8, 128.0];

/// Brightness needs only a minimum luminance above this floor.
const MIN_BRIGHTNESS_LUMA: f64 = 1.0e-4;
/// Levels requires every black/white span to be strictly above `1 / 255`.
const MIN_ANCHOR_SPAN: f64 = 1.0 / 255.0;
/// Curves requires both relative midpoint positions in `(1e-3, 1 - 1e-3)`.
const MIN_CURVE_POSITION: f64 = 1.0e-3;
/// Stable inclusive gain, slope and gamma range.
const MIN_GAIN: f64 = 0.25;
/// Stable inclusive gain, slope and gamma range.
const MAX_GAIN: f64 = 4.0;
/// Mapping parameters within this distance of the identity are a no-op.
const IDENTITY_EPSILON: f64 = 1.0e-6;
/// Pixels between cancellation checkpoints.
const CHECKPOINT_STRIDE: usize = 4096;
/// FNV-1a offset basis used by [`DeflickerGrade::semantic_fingerprint`].
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime used by [`DeflickerGrade::semantic_fingerprint`].
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Versioned domain separator for [`DeflickerGrade::semantic_fingerprint`].
const FINGERPRINT_DOMAIN: &[u8] = b"mondrian.deflicker-grade.v1\0";

/// Which sampled anchors participate in the color map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DeflickerStabilize {
    /// Scale by the reference/current black-point luminance ratio.
    Brightness,
    /// Per-channel affine map from the current black/white span to the reference.
    #[default]
    Levels,
    /// Levels plus a per-channel power curve through the reference midpoint.
    Curves,
}

impl DeflickerStabilize {
    /// Every stable authored choice, in workbook order.
    pub const ALL: [Self; 3] = [Self::Brightness, Self::Levels, Self::Curves];

    /// Stable authored string key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Brightness => "brightness",
            Self::Levels => "levels",
            Self::Curves => "curves",
        }
    }

    /// Resolve a stable authored string key.
    pub fn from_key(key: &str) -> Result<Self, DeflickerError> {
        match key {
            "brightness" => Ok(Self::Brightness),
            "levels" => Ok(Self::Levels),
            "curves" => Ok(Self::Curves),
            _ => Err(DeflickerError::Stabilize),
        }
    }
}

/// Why a Deflicker grade or execution request was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeflickerError {
    /// The stabilize key is not one of the three stable choices.
    #[error("deflicker stabilize key must be one of brightness, levels, or curves")]
    Stabilize,
    /// A named sampling centre is non-finite or outside ±1,000,000 pixels.
    #[error("deflicker {parameter} must be finite and within ±1000000 pixels")]
    Coordinate {
        /// Offending authored parameter name.
        parameter: &'static str,
    },
    /// The sampling radius is non-finite or outside the inclusive range `[1, 50]`.
    #[error("deflicker sample_size must be finite and within [1, 50] pixels")]
    SampleSize,
    /// Working-space luminance coefficients must all be finite.
    #[error("deflicker luminance_coefficients must all be finite")]
    LuminanceCoefficients,
    /// The reference offset is a forward (positive) instant.
    #[error("deflicker reference_offset must be zero or negative")]
    ReferenceOffset,
    /// The history span is not a positive duration covering the reference offset.
    #[error("deflicker history_span must be a positive duration that covers the reference offset")]
    HistorySpan,
}

impl DeflickerError {
    /// Authored parameter whose validation failed, for host diagnostics.
    #[must_use]
    pub const fn parameter(self) -> &'static str {
        match self {
            Self::Stabilize => "stabilize",
            Self::Coordinate { parameter } => parameter,
            Self::SampleSize => "sample_size",
            Self::LuminanceCoefficients => "luminance_coefficients",
            Self::ReferenceOffset => "reference_offset",
            Self::HistorySpan => "history_span",
        }
    }
}

/// One validated set of current- or reference-side sampling controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeflickerSampling {
    black_point: [f32; 2],
    midpoint: [f32; 2],
    white_point: [f32; 2],
    sample_size: f32,
}

impl Default for DeflickerSampling {
    fn default() -> Self {
        Self {
            black_point: DEFLICKER_DEFAULT_BLACK_POINT,
            midpoint: DEFLICKER_DEFAULT_MIDPOINT,
            white_point: DEFLICKER_DEFAULT_WHITE_POINT,
            sample_size: DEFLICKER_DEFAULT_SAMPLE_SIZE,
        }
    }
}

impl DeflickerSampling {
    /// Validate the three authored centres and the square sample radius.
    ///
    /// Centres must be finite and within ±1,000,000 pixels. `sample_size` is a
    /// spatial radius in pixels, finite and inclusive in `[1, 50]`. Negative
    /// zero is canonicalised so equal controls have equal bits and fingerprints.
    pub fn new(
        black_point: [f32; 2],
        midpoint: [f32; 2],
        white_point: [f32; 2],
        sample_size: f32,
    ) -> Result<Self, DeflickerError> {
        Ok(Self {
            black_point: validate_point("black_point", black_point)?,
            midpoint: validate_point("midpoint", midpoint)?,
            white_point: validate_point("white_point", white_point)?,
            sample_size: validate_sample_size(sample_size)?,
        })
    }

    /// Black-point sampling centre.
    #[must_use]
    pub const fn black_point(self) -> [f32; 2] {
        self.black_point
    }

    /// Midpoint sampling centre.
    #[must_use]
    pub const fn midpoint(self) -> [f32; 2] {
        self.midpoint
    }

    /// White-point sampling centre.
    #[must_use]
    pub const fn white_point(self) -> [f32; 2] {
        self.white_point
    }

    /// Square-window radius in pixels.
    #[must_use]
    pub const fn sample_size(self) -> f32 {
        self.sample_size
    }
}

/// Frozen current/reference sampling, temporal anchor and luminance controls.
///
/// This is the complete authored identity of one Deflicker render operation.
/// Frame statistics are not part of the grade; they are measured per call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeflickerGrade {
    stabilize: DeflickerStabilize,
    current: DeflickerSampling,
    reference: DeflickerSampling,
    reference_offset: TimelineTime,
    history_span: TimelineTime,
    luminance_coefficients: [f32; 3],
}

impl DeflickerGrade {
    /// Validate a Deflicker grade against its temporal history.
    ///
    /// `reference_offset` must be zero or a past instant. `history_span` must
    /// be a positive duration that covers that offset (`|offset| <= span`).
    /// `TimelineTime` is exact and finite by construction; the checks use its
    /// sign and checked arithmetic rather than floating projections.
    /// Luminance coefficients must all be finite; zero coefficients are allowed
    /// and simply make brightness mapping degenerate (frame untouched).
    pub fn new(
        stabilize: DeflickerStabilize,
        current: DeflickerSampling,
        reference: DeflickerSampling,
        reference_offset: TimelineTime,
        history_span: TimelineTime,
        luminance_coefficients: [f32; 3],
    ) -> Result<Self, DeflickerError> {
        if !reference_offset.is_zero() && !reference_offset.is_negative() {
            return Err(DeflickerError::ReferenceOffset);
        }
        if history_span.is_zero() || history_span.is_negative() {
            return Err(DeflickerError::HistorySpan);
        }
        let covered = history_span
            .checked_add(reference_offset)
            .is_ok_and(|remaining| !remaining.is_negative());
        if !covered {
            return Err(DeflickerError::HistorySpan);
        }
        if luminance_coefficients.iter().any(|coefficient| !coefficient.is_finite()) {
            return Err(DeflickerError::LuminanceCoefficients);
        }
        Ok(Self {
            stabilize,
            current,
            reference,
            reference_offset,
            history_span,
            luminance_coefficients,
        })
    }

    /// Freeze the two sets of exact sampling rectangles for the device.
    /// Each frame stores black, white, midpoint in required-anchor order.
    /// Control boundaries are split for the compensated comparison paths.
    pub fn gpu_controls(self, width: u32, height: u32) -> Option<[[f32; 4]; 10]> {
        if width.max(height) > (1 << f32::MANTISSA_DIGITS) {
            return None;
        }
        let mut cells = [[0.; 4]; 10];
        for (frame, sampling) in [self.current, self.reference].into_iter().enumerate() {
            for (index, point) in [
                sampling.black_point(),
                sampling.white_point(),
                sampling.midpoint(),
            ]
            .into_iter()
            .enumerate()
            {
                let [x0, y0, x1, y1] = sample_window(
                    width as usize,
                    height as usize,
                    point,
                    sampling.sample_size(),
                )?;
                cells[3 * frame + index] = [
                    x0 as f32,
                    y0 as f32,
                    (x1 - x0 + 1) as f32,
                    (y1 - y0 + 1) as f32,
                ];
            }
        }
        let [r, g, b] = self.luminance_coefficients;
        let anchors = match self.stabilize {
            DeflickerStabilize::Brightness => 1.,
            DeflickerStabilize::Levels => 2.,
            DeflickerStabilize::Curves => 3.,
        };
        cells[6] = [r, g, b, anchors];
        let split = |v: f64| [v as f32, (v - f64::from(v as f32)) as f32];
        let [a, b] = split(MIN_BRIGHTNESS_LUMA);
        let [c, d] = split(MIN_ANCHOR_SPAN);
        cells[7] = [a, b, c, d];
        let [a, b] = split(MIN_CURVE_POSITION);
        let [c, d] = split(1. - MIN_CURVE_POSITION);
        cells[8] = [a, b, c, d];
        let [a, b] = split(IDENTITY_EPSILON);
        cells[9] = [a, b, MIN_GAIN as f32, MAX_GAIN as f32];
        Some(cells)
    }

    /// Participating anchor mode.
    #[must_use]
    pub const fn stabilize(self) -> DeflickerStabilize {
        self.stabilize
    }

    /// Sampling controls evaluated at the output (current) time.
    #[must_use]
    pub const fn current(self) -> DeflickerSampling {
        self.current
    }

    /// Sampling controls frozen at the reference (pivot) time.
    #[must_use]
    pub const fn reference(self) -> DeflickerSampling {
        self.reference
    }

    /// Exact signed offset from the current time to the reference frame.
    #[must_use]
    pub const fn reference_offset(self) -> TimelineTime {
        self.reference_offset
    }

    /// Positive duration of the temporal history that covers the reference.
    #[must_use]
    pub const fn history_span(self) -> TimelineTime {
        self.history_span
    }

    /// Working-color-space luminance coefficients used by brightness mode.
    #[must_use]
    pub const fn luminance_coefficients(self) -> [f32; 3] {
        self.luminance_coefficients
    }

    /// Stable FNV-1a fingerprint of the complete grade identity.
    ///
    /// The hash covers the domain separator, the stabilize key, both sampling
    /// sets (all points and the radius, including controls unused by the
    /// selected mode), both exact temporal rationals and all luminance
    /// coefficient bits. It is independent of frame statistics.
    #[must_use]
    pub fn semantic_fingerprint(self) -> u64 {
        let mut hash = FNV1A_OFFSET_BASIS;
        fnv1a_write(&mut hash, FINGERPRINT_DOMAIN);
        fnv1a_write(&mut hash, self.stabilize.key().as_bytes());
        fnv1a_write(&mut hash, &[0]);
        for sampling in [self.current, self.reference] {
            for value in [
                sampling.black_point[0],
                sampling.black_point[1],
                sampling.midpoint[0],
                sampling.midpoint[1],
                sampling.white_point[0],
                sampling.white_point[1],
                sampling.sample_size,
            ] {
                fnv1a_write(&mut hash, &value.to_bits().to_le_bytes());
            }
        }
        for time in [self.reference_offset, self.history_span] {
            fnv1a_write(&mut hash, &time.numerator().to_le_bytes());
            fnv1a_write(&mut hash, &time.denominator().to_le_bytes());
        }
        for coefficient in self.luminance_coefficients {
            fnv1a_write(&mut hash, &coefficient.to_bits().to_le_bytes());
        }
        hash
    }
}

/// Failure of the cancellable full-frame adapter, preserving both failure kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeflickerControlledError<E> {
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

impl<E: std::fmt::Display> std::fmt::Display for DeflickerControlledError<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => write!(formatter, "deflicker checkpoint failed: {error}"),
            Self::ExtentMismatch { expected, actual } => {
                write!(
                    formatter,
                    "deflicker raster extent mismatch: expected {expected} pixels, got {actual}"
                )
            }
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for DeflickerControlledError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::ExtentMismatch { .. } => None,
        }
    }
}

/// Coverage-weighted RGB mean of one clamped square sample window.
///
/// The window is:
///
/// ```text
/// cx = clamp(point.x, 0, width - 1);  cy = clamp(point.y, 0, height - 1)
/// x0 = max(0, ceil(cx - radius));      x1 = min(width - 1, floor(cx + radius))
/// y0 = max(0, ceil(cy - radius));      y1 = min(height - 1, floor(cy + radius))
/// ```
///
/// Both endpoints are inclusive and the window never wraps. Only pixels with
/// finite `alpha > 0` and finite RGB participate: RGB is first clamped to
/// `[0, 1]`, then weighted by `clamp(alpha, 0, 1)`. Sums accumulate in f64 and
/// the mean is returned as f32. Missing coverage, an empty window, a malformed
/// extent or a non-finite result all yield `None`.
#[must_use]
pub fn sample_statistic(
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
    point: [f32; 2],
    radius: f32,
) -> Option<[f32; 3]> {
    if width == 0
        || height == 0
        || pixels.len() != width.checked_mul(height)?
        || point.iter().any(|coordinate| !coordinate.is_finite())
        || !radius.is_finite()
        || radius < 0.0
    {
        return None;
    }
    let [x0, y0, x1, y1] = sample_window(width, height, point, radius)?;
    let mut weighted_sum = [0.0_f64; 3];
    let mut total_weight = 0.0_f64;
    for row in y0..=y1 {
        let start = row * width;
        for column in x0..=x1 {
            let pixel = pixels[start + column];
            if !is_eligible(&pixel) {
                continue;
            }
            let weight = f64::from(pixel[3].clamp(0.0, 1.0));
            for channel in 0..3 {
                weighted_sum[channel] += weight * f64::from(pixel[channel].clamp(0.0, 1.0));
            }
            total_weight += weight;
        }
    }
    if !total_weight.is_finite()
        || total_weight <= 0.0
        || weighted_sum.iter().any(|sum| !sum.is_finite())
    {
        return None;
    }
    let mean = weighted_sum.map(|sum| (sum / total_weight).clamp(0.0, 1.0) as f32);
    mean.iter().all(|value| value.is_finite()).then_some(mean)
}

// One inclusive integer rectangle for both executors. The additions happen
// in f64 before ceil/floor so fractional points agree at exact cell edges.
fn sample_window(width: usize, height: usize, point: [f32; 2], radius: f32) -> Option<[usize; 4]> {
    if width == 0 || height == 0 {
        return None;
    }
    let max_x = (width - 1) as f64;
    let max_y = (height - 1) as f64;
    let centre_x = f64::from(point[0]).clamp(0.0, max_x);
    let centre_y = f64::from(point[1]).clamp(0.0, max_y);
    let radius = f64::from(radius);
    let x0 = (centre_x - radius).ceil().clamp(0.0, max_x) as usize;
    let x1 = (centre_x + radius).floor().clamp(0.0, max_x) as usize;
    let y0 = (centre_y - radius).ceil().clamp(0.0, max_y) as usize;
    let y1 = (centre_y + radius).floor().clamp(0.0, max_y) as usize;
    if x0 > x1 || y0 > y1 {
        return None;
    }

    Some([x0, y0, x1, y1])
}

/// Apply Deflicker to a complete frame using an optional reference frame.
///
/// Both frames are complete, row-major, straight-alpha Float32 rasters of
/// `width * height` pixels. A length mismatch is reported before any work.
/// When `reference` is `None`, the current frame is sampled as its own
/// reference. A zero `reference_offset` is always a bit-identical identity.
///
/// Current-side anchors come from `grade.current()`; reference-side anchors
/// come from `grade.reference()` on the reference pixels. The statistics are
/// reduced before the map is built. Missing required anchors, insufficient
/// span/contrast, out-of-range gain or gamma, or invalid midpoint positions
/// leave the whole frame bit-identical and return `Ok(false)`: no partial or
/// weakened correction is applied. A near-identity map (parameters within
/// `1e-6` of the identity; for curves that means gain/slope 1, offset 0 and
/// exponent 1) is also a bit-identical no-op.
///
/// The returned flag is `true` only if at least one output RGB bit changed.
/// Alpha is never modified. Pixels with finite `alpha > 0` and finite RGB are
/// transformed with `clamp(..., 0, 1)` and compare bit-for-bit against the
/// original before being written; all other pixels are untouched.
///
/// Cancellation is polled once before sampling and once at every 4096-pixel
/// chunk boundary *before* the first pixel is committed. Therefore every error
/// returned by this function, including [`DeflickerControlledError::Checkpoint`],
/// leaves `current` bit-identical. The commit sweep itself does not poll, so a
/// cancellation raised while it runs is observed by the caller after return.
/// No full-frame scratch plane is allocated.
pub fn deflicker_frame_with_reference_f32<E>(
    current: &mut [[f32; 4]],
    reference: Option<&[[f32; 4]]>,
    width: usize,
    height: usize,
    grade: &DeflickerGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, DeflickerControlledError<E>> {
    let Some(expected) = width.checked_mul(height) else {
        return Err(DeflickerControlledError::ExtentMismatch {
            expected: usize::MAX,
            actual: current.len(),
        });
    };
    if current.len() != expected {
        return Err(DeflickerControlledError::ExtentMismatch { expected, actual: current.len() });
    }
    if let Some(reference_pixels) = reference
        && reference_pixels.len() != expected
    {
        return Err(DeflickerControlledError::ExtentMismatch {
            expected,
            actual: reference_pixels.len(),
        });
    }

    checkpoint().map_err(DeflickerControlledError::Checkpoint)?;
    if grade.reference_offset().is_zero() {
        return Ok(false);
    }

    let stabilize = grade.stabilize();
    let Some(current_anchors) =
        collect_anchors(&*current, width, height, grade.current(), stabilize)
    else {
        return Ok(false);
    };
    let reference_anchors = match reference {
        Some(reference_pixels) => {
            let Some(anchors) = collect_anchors(
                reference_pixels,
                width,
                height,
                grade.reference(),
                stabilize,
            ) else {
                return Ok(false);
            };
            anchors
        }
        None => current_anchors,
    };
    let Some(mapping) = build_mapping(grade, current_anchors, reference_anchors) else {
        return Ok(false);
    };
    if mapping.near_identity {
        return Ok(false);
    }

    // Poll every chunk boundary before the first pixel is committed. This
    // keeps every error path bit-identical on `current` without a rollback
    // plane or any full-frame allocation.
    for _ in current.chunks(CHECKPOINT_STRIDE) {
        checkpoint().map_err(DeflickerControlledError::Checkpoint)?;
    }
    let mut changed = false;
    for pixel in current.iter_mut() {
        if !is_eligible(pixel) {
            continue;
        }
        let original = [pixel[0], pixel[1], pixel[2]];
        for (channel, value) in original.into_iter().enumerate() {
            let mapped = mapping.channels[channel].apply(value);
            if mapped.to_bits() != value.to_bits() {
                pixel[channel] = mapped;
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// Executor-facing alias for [`deflicker_frame_with_reference_f32`].
pub fn apply_deflicker_f32_controlled<E>(
    current: &mut [[f32; 4]],
    reference: Option<&[[f32; 4]]>,
    width: usize,
    height: usize,
    grade: &DeflickerGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, DeflickerControlledError<E>> {
    deflicker_frame_with_reference_f32(current, reference, width, height, grade, checkpoint)
}

/// Straight-alpha eligibility shared by sampling and transformation.
///
/// Non-finite alpha is treated like absent coverage, mirroring the Auto Correct
/// kernel. Alpha is never clamped or rewritten on surviving pixels.
fn is_eligible(pixel: &[f32; 4]) -> bool {
    pixel[3].is_finite()
        && pixel[3] > 0.0
        && pixel[0].is_finite()
        && pixel[1].is_finite()
        && pixel[2].is_finite()
}

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn validate_point(parameter: &'static str, point: [f32; 2]) -> Result<[f32; 2], DeflickerError> {
    if point
        .iter()
        .any(|coordinate| !coordinate.is_finite() || coordinate.abs() > DEFLICKER_MAX_COORDINATE)
    {
        return Err(DeflickerError::Coordinate { parameter });
    }
    Ok(point.map(canonical_zero))
}

fn validate_sample_size(sample_size: f32) -> Result<f32, DeflickerError> {
    if !sample_size.is_finite()
        || !(DEFLICKER_MIN_SAMPLE_SIZE..=DEFLICKER_MAX_SAMPLE_SIZE).contains(&sample_size)
    {
        return Err(DeflickerError::SampleSize);
    }
    Ok(canonical_zero(sample_size))
}

#[derive(Clone, Copy)]
struct DeflickerAnchors {
    black: [f32; 3],
    midpoint: [f32; 3],
    white: [f32; 3],
}

/// Sample only the anchors the selected stable mode actually uses.
fn collect_anchors(
    pixels: &[[f32; 4]],
    width: usize,
    height: usize,
    sampling: DeflickerSampling,
    stabilize: DeflickerStabilize,
) -> Option<DeflickerAnchors> {
    let black = sample_statistic(
        pixels,
        width,
        height,
        sampling.black_point(),
        sampling.sample_size(),
    )?;
    let midpoint = if stabilize == DeflickerStabilize::Curves {
        sample_statistic(
            pixels,
            width,
            height,
            sampling.midpoint(),
            sampling.sample_size(),
        )?
    } else {
        [0.0; 3]
    };
    let white = if stabilize == DeflickerStabilize::Brightness {
        [0.0; 3]
    } else {
        sample_statistic(
            pixels,
            width,
            height,
            sampling.white_point(),
            sampling.sample_size(),
        )?
    };
    Some(DeflickerAnchors { black, midpoint, white })
}

#[derive(Clone, Copy)]
struct ChannelLevels {
    gain: f64,
    offset: f64,
}

/// Validate the per-channel levels map from the current to the reference span.
fn channel_levels(
    current_black: f32,
    current_white: f32,
    reference_black: f32,
    reference_white: f32,
) -> Option<ChannelLevels> {
    let current_span = f64::from(current_white) - f64::from(current_black);
    let reference_span = f64::from(reference_white) - f64::from(reference_black);
    if current_span <= MIN_ANCHOR_SPAN || reference_span <= MIN_ANCHOR_SPAN {
        return None;
    }
    let gain = reference_span / current_span;
    if !gain.is_finite() || !(MIN_GAIN..=MAX_GAIN).contains(&gain) {
        return None;
    }
    let offset = f64::from(reference_black) - gain * f64::from(current_black);
    if !offset.is_finite() {
        return None;
    }
    Some(ChannelLevels { gain, offset })
}

#[derive(Clone, Copy)]
enum ChannelMap {
    Brightness {
        gain: f64,
    },
    Levels {
        gain: f64,
        offset: f64,
    },
    Curves {
        current_black: f64,
        current_span: f64,
        reference_black: f64,
        reference_span: f64,
        gamma: f64,
    },
}

impl ChannelMap {
    /// Transform one finite channel value and clamp the result to `[0, 1]`.
    fn apply(self, value: f32) -> f32 {
        let x = f64::from(value);
        let mapped = match self {
            Self::Brightness { gain } => gain * x,
            Self::Levels { gain, offset } => gain * x + offset,
            Self::Curves {
                current_black,
                current_span,
                reference_black,
                reference_span,
                gamma,
            } => {
                let t = ((x - current_black) / current_span).clamp(0.0, 1.0);
                reference_black + reference_span * t.powf(gamma)
            }
        };
        if !mapped.is_finite() {
            return value;
        }
        mapped.clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Copy)]
struct DeflickerMapping {
    channels: [ChannelMap; 3],
    near_identity: bool,
}

fn luminance(rgb: [f32; 3], coefficients: [f32; 3]) -> f64 {
    rgb.into_iter()
        .zip(coefficients)
        .map(|(sample, coefficient)| f64::from(sample) * f64::from(coefficient))
        .sum()
}

/// Build the channel maps from the measured anchors.
///
/// `None` means a required anchor is missing or a guard failed; the caller
/// must leave the whole frame unchanged. A mapping is near-identity when its
/// parameters are within `1e-6` of identity: `gain ≈ 1` for brightness;
/// `gain ≈ 1, offset ≈ 0` for levels; plus `gamma ≈ 1` for curves. Coincident
/// anchor sets therefore leave the frame untouched for every mode, including
/// curves (the curve is expressed in normalised current/reference coordinates).
fn build_mapping(
    grade: &DeflickerGrade,
    current: DeflickerAnchors,
    reference: DeflickerAnchors,
) -> Option<DeflickerMapping> {
    let coefficients = grade.luminance_coefficients();
    match grade.stabilize() {
        DeflickerStabilize::Brightness => {
            let current_luma = luminance(current.black, coefficients);
            let reference_luma = luminance(reference.black, coefficients);
            if !current_luma.is_finite()
                || !reference_luma.is_finite()
                || current_luma < MIN_BRIGHTNESS_LUMA
                || reference_luma < MIN_BRIGHTNESS_LUMA
            {
                return None;
            }
            let gain = reference_luma / current_luma;
            if !gain.is_finite() || !(MIN_GAIN..=MAX_GAIN).contains(&gain) {
                return None;
            }
            let channel = ChannelMap::Brightness { gain };
            Some(DeflickerMapping {
                channels: [channel; 3],
                near_identity: (gain - 1.0).abs() <= IDENTITY_EPSILON,
            })
        }
        DeflickerStabilize::Levels => {
            let mut channels = [ChannelMap::Brightness { gain: 1.0 }; 3];
            let mut near_identity = true;
            for (channel, channel_map) in channels.iter_mut().enumerate() {
                let levels = channel_levels(
                    current.black[channel],
                    current.white[channel],
                    reference.black[channel],
                    reference.white[channel],
                )?;
                near_identity &= (levels.gain - 1.0).abs() <= IDENTITY_EPSILON
                    && levels.offset.abs() <= IDENTITY_EPSILON;
                *channel_map = ChannelMap::Levels { gain: levels.gain, offset: levels.offset };
            }
            Some(DeflickerMapping { channels, near_identity })
        }
        DeflickerStabilize::Curves => {
            let mut channels = [ChannelMap::Brightness { gain: 1.0 }; 3];
            let mut near_identity = true;
            for (channel, channel_map) in channels.iter_mut().enumerate() {
                let levels = channel_levels(
                    current.black[channel],
                    current.white[channel],
                    reference.black[channel],
                    reference.white[channel],
                )?;
                let current_black = f64::from(current.black[channel]);
                let current_white = f64::from(current.white[channel]);
                let reference_black = f64::from(reference.black[channel]);
                let reference_white = f64::from(reference.white[channel]);
                let current_span = current_white - current_black;
                let reference_span = reference_white - reference_black;
                let u = (f64::from(current.midpoint[channel]) - current_black) / current_span;
                let v = (f64::from(reference.midpoint[channel]) - reference_black) / reference_span;
                if !u.is_finite()
                    || !v.is_finite()
                    || !(MIN_CURVE_POSITION..(1.0 - MIN_CURVE_POSITION)).contains(&u)
                    || !(MIN_CURVE_POSITION..(1.0 - MIN_CURVE_POSITION)).contains(&v)
                {
                    return None;
                }
                let gamma = v.ln() / u.ln();
                if !gamma.is_finite() || !(MIN_GAIN..=MAX_GAIN).contains(&gamma) {
                    return None;
                }
                near_identity &= (levels.gain - 1.0).abs() <= IDENTITY_EPSILON
                    && levels.offset.abs() <= IDENTITY_EPSILON
                    && (gamma - 1.0).abs() <= IDENTITY_EPSILON;
                *channel_map = ChannelMap::Curves {
                    current_black,
                    current_span,
                    reference_black,
                    reference_span,
                    gamma,
                };
            }
            Some(DeflickerMapping { channels, near_identity })
        }
    }
}

fn fnv1a_write(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(FNV1A_PRIME);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::TimelineTime;
    use std::ops::RangeInclusive;

    const BT709: [f32; 3] = [0.2126, 0.7152, 0.0722];
    const TEST_WIDTH: usize = 9;
    const TEST_HEIGHT: usize = 5;
    type WindowCase = ([f32; 2], f32, RangeInclusive<usize>, RangeInclusive<usize>);
    type AnchorCase = (
        DeflickerStabilize,
        [[f32; 3]; 3],
        [[f32; 3]; 3],
        &'static str,
    );

    fn bits(frame: &[[f32; 4]]) -> Vec<[u32; 4]> {
        frame.iter().map(|pixel| (*pixel).map(|value| value.to_bits())).collect()
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 1.0e-6,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_pixel_close(actual: [f32; 4], expected: [f32; 4]) {
        for channel in 0..3 {
            assert_close(actual[channel], expected[channel]);
        }
        assert_eq!(
            actual[3].to_bits(),
            expected[3].to_bits(),
            "alpha bits must be preserved"
        );
    }

    fn make_sampling(
        black: [f32; 2],
        midpoint: [f32; 2],
        white: [f32; 2],
        sample_size: f32,
    ) -> DeflickerSampling {
        DeflickerSampling::new(black, midpoint, white, sample_size).expect("valid sampling")
    }

    fn make_grade(
        stabilize: DeflickerStabilize,
        current: DeflickerSampling,
        reference: DeflickerSampling,
        reference_offset: TimelineTime,
    ) -> DeflickerGrade {
        DeflickerGrade::new(
            stabilize,
            current,
            reference,
            reference_offset,
            TimelineTime::ONE,
            BT709,
        )
        .expect("valid grade")
    }

    /// Sample controls for the `anchored_frame` geometry: three 3x3 blocks on
    /// rows 1..=3; probe rows 0 and 4 sit outside every sample window.
    fn anchored_sampling() -> DeflickerSampling {
        make_sampling([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 1.0)
    }

    fn anchored_frame(
        black: [f32; 3],
        midpoint: [f32; 3],
        white: [f32; 3],
        probe: [f32; 4],
    ) -> Vec<[f32; 4]> {
        let mut frame = vec![probe; TEST_WIDTH * TEST_HEIGHT];
        for y in 1..=3 {
            for x in 0..TEST_WIDTH {
                let rgb = if x <= 2 {
                    black
                } else if x <= 5 {
                    midpoint
                } else {
                    white
                };
                frame[y * TEST_WIDTH + x] = [rgb[0], rgb[1], rgb[2], 1.0];
            }
        }
        frame
    }

    fn blank_block(frame: &mut [[f32; 4]], columns: RangeInclusive<usize>) {
        for y in 1..=3 {
            for x in columns.clone() {
                frame[y * TEST_WIDTH + x] = [0.0; 4];
            }
        }
    }

    fn run_quiet(
        current: &mut [[f32; 4]],
        reference: Option<&[[f32; 4]]>,
        width: usize,
        height: usize,
        grade: &DeflickerGrade,
    ) -> Result<bool, DeflickerControlledError<u32>> {
        let mut checkpoint = || Ok::<(), u32>(());
        deflicker_frame_with_reference_f32(
            current,
            reference,
            width,
            height,
            grade,
            &mut checkpoint,
        )
    }

    fn anchors(black: [f32; 3], midpoint: [f32; 3], white: [f32; 3]) -> [[f32; 3]; 3] {
        [black, midpoint, white]
    }

    fn fingerprint(
        stabilize: DeflickerStabilize,
        current: DeflickerSampling,
        reference: DeflickerSampling,
        reference_offset: TimelineTime,
        history_span: TimelineTime,
        luminance_coefficients: [f32; 3],
    ) -> u64 {
        DeflickerGrade::new(
            stabilize,
            current,
            reference,
            reference_offset,
            history_span,
            luminance_coefficients,
        )
        .expect("valid fingerprint grade")
        .semantic_fingerprint()
    }

    #[test]
    fn stabilize_keys_are_stable_and_default_to_levels() {
        assert_eq!(
            DeflickerStabilize::ALL,
            [
                DeflickerStabilize::Brightness,
                DeflickerStabilize::Levels,
                DeflickerStabilize::Curves,
            ]
        );
        assert_eq!(DeflickerStabilize::default(), DeflickerStabilize::Levels);
        assert_eq!(DeflickerStabilize::Brightness.key(), "brightness");
        assert_eq!(DeflickerStabilize::Levels.key(), "levels");
        assert_eq!(DeflickerStabilize::Curves.key(), "curves");
        for stabilize in DeflickerStabilize::ALL {
            assert_eq!(DeflickerStabilize::from_key(stabilize.key()), Ok(stabilize));
        }
        assert_eq!(
            DeflickerStabilize::from_key("Brightness"),
            Err(DeflickerError::Stabilize)
        );
        assert_eq!(
            DeflickerStabilize::from_key(""),
            Err(DeflickerError::Stabilize)
        );
        assert_eq!(DeflickerError::Stabilize.parameter(), "stabilize");
        assert!(DeflickerError::Stabilize.to_string().contains("stabilize"));
    }

    #[test]
    fn sampling_validation_names_parameters_and_canonicalizes_zero() {
        let valid = DeflickerSampling::new([-0.0, 2.0], [3.0, -0.0], [5.0, 6.0], 3.0)
            .expect("valid sampling");
        assert_eq!(valid.black_point()[0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(valid.black_point()[1], 2.0);
        assert_eq!(valid.midpoint()[0], 3.0);
        assert_eq!(valid.midpoint()[1].to_bits(), 0.0_f32.to_bits());
        assert_eq!(valid.white_point(), [5.0, 6.0]);
        assert_eq!(valid.sample_size(), 3.0);
        assert_eq!(
            DeflickerSampling::default(),
            make_sampling([51.2, 128.0], [128.0, 128.0], [204.8, 128.0], 3.0)
        );

        assert_eq!(
            DeflickerSampling::new([f32::NAN, 0.0], [0.0; 2], [0.0; 2], 3.0),
            Err(DeflickerError::Coordinate { parameter: "black_point" })
        );
        assert_eq!(
            DeflickerSampling::new([0.0; 2], [f32::INFINITY, 0.0], [0.0; 2], 3.0),
            Err(DeflickerError::Coordinate { parameter: "midpoint" })
        );
        assert_eq!(
            DeflickerSampling::new([0.0; 2], [0.0; 2], [1_000_001.0, 0.0], 3.0),
            Err(DeflickerError::Coordinate { parameter: "white_point" })
        );
        assert_eq!(
            DeflickerSampling::new([-1_000_001.0, 0.0], [0.0; 2], [0.0; 2], 3.0),
            Err(DeflickerError::Coordinate { parameter: "black_point" })
        );
        assert!(
            DeflickerSampling::new([1_000_000.0, -1_000_000.0], [0.0; 2], [0.0; 2], 1.0).is_ok()
        );

        for sample_size in [0.0, 0.5, 50.000_01, 51.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                DeflickerSampling::new([0.0; 2], [0.0; 2], [0.0; 2], sample_size),
                Err(DeflickerError::SampleSize),
                "sample_size {sample_size}"
            );
        }
        for sample_size in [1.0, 3.5, 50.0] {
            assert_eq!(
                DeflickerSampling::new([0.0; 2], [0.0; 2], [0.0; 2], sample_size)
                    .expect("inclusive bounds")
                    .sample_size(),
                sample_size
            );
        }
        for error in [
            DeflickerError::Coordinate { parameter: "black_point" },
            DeflickerError::Coordinate { parameter: "midpoint" },
            DeflickerError::Coordinate { parameter: "white_point" },
            DeflickerError::SampleSize,
        ] {
            assert!(error.to_string().contains(error.parameter()));
        }
        assert_eq!(
            DeflickerError::Coordinate { parameter: "midpoint" }.parameter(),
            "midpoint"
        );
    }

    #[test]
    fn grade_validation_enforces_temporal_bounds_and_accessors() {
        let sampling = anchored_sampling();
        let other = make_sampling([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 2.0);
        let half = TimelineTime::new(-1, 2).expect("exact half");
        let quarter = TimelineTime::new(-1, 4).expect("exact quarter");
        let valid = DeflickerGrade::new(
            DeflickerStabilize::Curves,
            sampling,
            other,
            half,
            TimelineTime::ONE,
            BT709,
        )
        .expect("valid grade");
        assert_eq!(valid.stabilize(), DeflickerStabilize::Curves);
        assert_eq!(valid.current(), sampling);
        assert_eq!(valid.reference(), other);
        assert_eq!(valid.reference_offset(), half);
        assert_eq!(valid.history_span(), TimelineTime::ONE);
        assert_eq!(valid.luminance_coefficients(), BT709);

        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::ONE,
                TimelineTime::ONE,
                BT709
            ),
            Err(DeflickerError::ReferenceOffset)
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::new(1, 2).expect("half"),
                TimelineTime::ONE,
                BT709
            ),
            Err(DeflickerError::ReferenceOffset)
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::ZERO,
                TimelineTime::ZERO,
                BT709
            ),
            Err(DeflickerError::HistorySpan)
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::ZERO,
                TimelineTime::NEGATIVE_ONE,
                BT709
            ),
            Err(DeflickerError::HistorySpan)
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                half,
                quarter,
                BT709
            ),
            Err(DeflickerError::HistorySpan)
        );
        assert!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                half,
                TimelineTime::new(1, 2).expect("positive half span"),
                BT709
            )
            .is_ok(),
            "a history span exactly equal to the offset covers it"
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::ZERO,
                TimelineTime::ONE,
                [0.2126, f32::INFINITY, 0.0722]
            ),
            Err(DeflickerError::LuminanceCoefficients)
        );
        assert_eq!(
            DeflickerGrade::new(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::ZERO,
                TimelineTime::ONE,
                [f32::NAN, 0.7152, 0.0722]
            ),
            Err(DeflickerError::LuminanceCoefficients)
        );
        assert_eq!(
            DeflickerError::ReferenceOffset.parameter(),
            "reference_offset"
        );
        assert_eq!(DeflickerError::HistorySpan.parameter(), "history_span");
        assert!(DeflickerError::ReferenceOffset.to_string().contains("reference_offset"));
        assert!(DeflickerError::HistorySpan.to_string().contains("history_span"));
        assert!(DeflickerError::LuminanceCoefficients
            .to_string()
            .contains("luminance_coefficients"));
    }

    #[test]
    fn semantic_fingerprint_is_stable_and_sensitive_to_every_field() {
        let sampling = anchored_sampling();
        let half = TimelineTime::new(-1, 2).expect("half");
        let base = fingerprint(
            DeflickerStabilize::Levels,
            sampling,
            sampling,
            half,
            TimelineTime::ONE,
            BT709,
        );
        assert_eq!(base, 0x7ea4_c346_30f7_923f, "pinned FNV-1a value");
        assert_eq!(
            base,
            fingerprint(
                DeflickerStabilize::Levels,
                anchored_sampling(),
                anchored_sampling(),
                TimelineTime::new(-1, 2).expect("half"),
                TimelineTime::ONE,
                BT709,
            ),
            "rebuilt equal grade must hash identically"
        );

        let moved_black = make_sampling([2.0, 2.0], [4.0, 2.0], [7.0, 2.0], 1.0);
        let moved_midpoint = make_sampling([1.0, 2.0], [5.0, 2.0], [7.0, 2.0], 1.0);
        let moved_white = make_sampling([1.0, 2.0], [4.0, 2.0], [8.0, 2.0], 1.0);
        let resized = make_sampling([1.0, 2.0], [4.0, 2.0], [7.0, 2.0], 2.0);
        let variants = [
            fingerprint(
                DeflickerStabilize::Brightness,
                sampling,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Curves,
                sampling,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                moved_black,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                moved_midpoint,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                moved_white,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                resized,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                moved_black,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                moved_midpoint,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                moved_white,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                resized,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                TimelineTime::new(-1, 4).expect("quarter"),
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                half,
                TimelineTime::new(2, 1).expect("two"),
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                sampling,
                sampling,
                half,
                TimelineTime::ONE,
                [0.2126, 0.7152, 0.0723],
            ),
        ];
        for (index, variant) in variants.into_iter().enumerate() {
            assert_ne!(variant, base, "fingerprint variant {index} must differ");
        }
        assert_eq!(
            fingerprint(
                DeflickerStabilize::Levels,
                moved_midpoint,
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            fingerprint(
                DeflickerStabilize::Levels,
                make_sampling([1.0, 2.0], [5.0, 2.0], [7.0, 2.0], 1.0),
                sampling,
                half,
                TimelineTime::ONE,
                BT709,
            ),
            "an unused midpoint still participates deterministically"
        );
    }

    fn sample_grid() -> Vec<[f32; 4]> {
        (0..81)
            .map(|index| {
                let row = (index / 9) as f32;
                let column = (index % 9) as f32;
                [column * 0.1, row * 0.1, 0.5, 1.0]
            })
            .collect()
    }

    fn mean_over(
        grid: &[[f32; 4]],
        width: usize,
        rows: RangeInclusive<usize>,
        columns: RangeInclusive<usize>,
    ) -> [f32; 3] {
        let mut sum = [0.0_f64; 3];
        let mut count = 0.0_f64;
        for row in rows {
            for column in columns.clone() {
                let pixel = grid[row * width + column];
                for channel in 0..3 {
                    sum[channel] += f64::from(pixel[channel]);
                }
                count += 1.0;
            }
        }
        sum.map(|value| (value / count) as f32)
    }

    #[test]
    fn deflicker_device_windows_freeze_both_anchor_sets_in_required_order() {
        let current = make_sampling([-2.0, 2.5], [4.75, 2.25], [7.5, 99.], 1.25);
        let reference = make_sampling([1., 1.], [51., 59.], [200., 200.], 50.);
        for (index, mode) in DeflickerStabilize::ALL.into_iter().enumerate() {
            let grade = make_grade(mode, current, reference, TimelineTime::new(-1, 25).unwrap());
            let controls = grade.gpu_controls(128, 128).unwrap();
            assert_eq!(controls[0], [0., 2., 2., 2.]);
            assert_eq!(controls[1], [7., 98., 2., 3.]);
            assert_eq!(controls[2], [4., 1., 3., 3.]);
            assert_eq!(controls[3], [0., 0., 52., 52.]);
            assert_eq!(controls[4], [77., 77., 51., 51.]);
            assert_eq!(controls[5], [1., 9., 101., 101.]);
            assert_eq!(controls[6][..3], BT709);
            assert_eq!(controls[6][3], (index + 1) as f32);
            assert!(grade.gpu_controls(0, 1).is_none());
            assert!(grade.gpu_controls(1, 0).is_none());
            assert!(grade.gpu_controls(1, u32::MAX).is_none());
        }
    }

    #[test]
    fn sample_window_uses_ceil_floor_and_clips_to_the_frame() {
        let grid = sample_grid();
        let cases: [WindowCase; 4] = [
            ([4.0, 4.0], 1.0, 3..=5, 3..=5),    // radius 1 -> 3x3
            ([4.0, 4.0], 3.0, 1..=7, 1..=7),    // radius 3 -> 7x7
            ([4.5, 4.5], 1.0, 4..=5, 4..=5),    // ceil/floor endpoints
            ([-2.0, 100.0], 3.0, 5..=8, 0..=3), // centre clamped to the corner
        ];
        for (point, radius, rows, columns) in cases {
            let expected = mean_over(&grid, 9, rows, columns);
            let actual = sample_statistic(&grid, 9, 9, point, radius).expect("covered window");
            for channel in 0..3 {
                assert_close(actual[channel], expected[channel]);
            }
        }
        assert_eq!(
            sample_statistic(&grid, 9, 9, [4.5, 4.5], 0.0),
            None,
            "a fractional centre with a zero radius covers no pixel"
        );
        assert_eq!(sample_statistic(&grid, 9, 9, [f32::NAN, 0.0], 1.0), None);
        assert_eq!(sample_statistic(&grid, 9, 9, [0.0, 0.0], f32::NAN), None);
        assert_eq!(sample_statistic(&grid, 0, 9, [0.0, 0.0], 1.0), None);
        assert_eq!(sample_statistic(&grid, 8, 9, [0.0, 0.0], 1.0), None);
    }

    #[test]
    fn sample_statistic_is_coverage_weighted_and_skips_ineligible_pixels() {
        // One 3x3 window around (1, 1), radius 1:
        //   pixel             alpha  weight  effective RGB
        //   1 [0.2, 0.4, 0.6]   0.5    0.5    [0.2, 0.4, 0.6]
        //   2 [0.8, 0.2, 0.4]   0.5    0.5    [0.8, 0.2, 0.4]
        //   3 [1.0, 0.0, 0.0]   1.0    1.0    [1.0, 0.0, 0.0]
        //   4 [0.0, 1.0, 0.0]   0.0    -      skipped (zero coverage)
        //   5 [NaN, 0.5, 0.5]   1.0    -      skipped (non-finite RGB)
        //   6 [0.0, inf, 0.0]   1.0    -      skipped (non-finite RGB)
        //   7 [5.0, -2.0, 0.5]  1.0    1.0    [1.0, 0.0, 0.5] after clamp
        //   8 [0.4, 0.4, 0.4]   2.0    1.0    weight clamps to 1
        //   9 [0.6, 0.6, 0.6]   0.25   0.25   [0.6, 0.6, 0.6]
        // total weight = 0.5 + 0.5 + 1 + 1 + 1 + 0.25 = 4.25
        // sums         = [3.05, 0.85, 1.55] / 4.25
        let pixels = vec![
            [0.2, 0.4, 0.6, 0.5],
            [0.8, 0.2, 0.4, 0.5],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.0, f32::INFINITY, 0.0, 1.0],
            [5.0, -2.0, 0.5, 1.0],
            [0.4, 0.4, 0.4, 2.0],
            [0.6, 0.6, 0.6, 0.25],
        ];
        let mean = sample_statistic(&pixels, 3, 3, [1.0, 1.0], 1.0).expect("positive coverage");
        assert_close(mean[0], 3.05 / 4.25);
        assert_close(mean[1], 0.85 / 4.25);
        assert_close(mean[2], 1.55 / 4.25);

        assert_eq!(
            sample_statistic(&[[0.9, 0.9, 0.9, 0.0]; 4], 2, 2, [0.0, 0.0], 1.0),
            None,
            "zero coverage is missing, never black"
        );
        assert_eq!(
            sample_statistic(&[[0.9, 0.9, 0.9, f32::NAN]; 4], 2, 2, [0.0, 0.0], 1.0),
            None,
            "non-finite alpha carries no coverage"
        );
        assert_eq!(
            sample_statistic(&[[0.9, 0.9, 0.9, f32::INFINITY]; 4], 2, 2, [0.0, 0.0], 1.0),
            None,
            "non-finite alpha is not clamped into coverage"
        );
        assert_eq!(
            sample_statistic(&[[f32::NAN, 0.0, 0.0, 1.0]; 4], 2, 2, [0.0, 0.0], 1.0),
            None
        );
    }

    #[test]
    fn first_frame_and_equal_anchors_are_bit_identical() {
        let sampling = anchored_sampling();
        let mut source = anchored_frame([0.25; 3], [0.45; 3], [0.70; 3], [0.1, 0.3, 0.6, 1.0]);
        source[0] = [f32::NAN, 0.2, 0.2, 1.0];
        source[8] = [0.9, 0.9, 0.9, 0.0];
        let reference = anchored_frame([0.50; 3], [0.60; 3], [0.90; 3], [0.6, 0.6, 0.6, 0.8]);
        let original = bits(&source);

        // reference_offset == 0 is a bit-identical identity for every mode,
        // even after the reference and the probes would otherwise change.
        for stabilize in DeflickerStabilize::ALL {
            let mut frame = source.clone();
            let grade = make_grade(stabilize, sampling, sampling, TimelineTime::ZERO);
            let mut calls = 0_u32;
            let mut checkpoint = || {
                calls += 1;
                Ok::<(), u32>(())
            };
            let result = deflicker_frame_with_reference_f32(
                &mut frame,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade,
                &mut checkpoint,
            );
            assert_eq!(result, Ok(false), "{stabilize:?} offset zero");
            assert_eq!(bits(&frame), original, "{stabilize:?} offset zero bits");
            assert_eq!(
                calls, 1,
                "{stabilize:?} offset zero polls only the initial checkpoint"
            );
        }

        // Coincident anchor sets are a no-op within 1e-6 for every mode, even
        // though the probe rows (outside every window) differ between frames.
        let equal_reference = anchored_frame([0.25; 3], [0.45; 3], [0.70; 3], [0.8, 0.7, 0.5, 0.5]);
        for stabilize in DeflickerStabilize::ALL {
            let mut frame = source.clone();
            let grade = make_grade(stabilize, sampling, sampling, TimelineTime::NEGATIVE_ONE);
            assert_eq!(
                run_quiet(
                    &mut frame,
                    Some(&equal_reference),
                    TEST_WIDTH,
                    TEST_HEIGHT,
                    &grade
                ),
                Ok(false),
                "{stabilize:?} equal anchors"
            );
            assert_eq!(bits(&frame), original, "{stabilize:?} equal anchors bits");
        }

        // Absent reference: the current frame is its own reference.
        let mut frame = source;
        let grade = make_grade(
            DeflickerStabilize::Curves,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        assert_eq!(
            run_quiet(&mut frame, None, TEST_WIDTH, TEST_HEIGHT, &grade),
            Ok(false)
        );
        assert_eq!(bits(&frame), original);
    }

    #[test]
    fn missing_required_anchors_leave_the_whole_frame_unchanged() {
        let sampling = anchored_sampling();
        let offset = TimelineTime::NEGATIVE_ONE;
        let probe = [0.3, 0.4, 0.5, 1.0];
        let reference_probe = [0.6, 0.5, 0.4, 1.0];

        // Levels requires the current white window.
        let mut current = anchored_frame([0.2; 3], [0.4; 3], [0.8; 3], probe);
        let reference = anchored_frame([0.1; 3], [0.4; 3], [0.9; 3], reference_probe);
        blank_block(&mut current, 6..=8);
        let before = bits(&current);
        let grade = make_grade(DeflickerStabilize::Levels, sampling, sampling, offset);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(false)
        );
        assert_eq!(bits(&current), before);

        // Levels requires the reference white window too.
        let mut current = anchored_frame([0.2; 3], [0.4; 3], [0.8; 3], probe);
        let mut reference = anchored_frame([0.1; 3], [0.4; 3], [0.9; 3], reference_probe);
        blank_block(&mut reference, 6..=8);
        let before = bits(&current);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(false)
        );
        assert_eq!(bits(&current), before);

        // Brightness requires the current black window.
        let mut current = anchored_frame([0.25; 3], [0.45; 3], [0.7; 3], probe);
        let reference = anchored_frame([0.5; 3], [0.45; 3], [0.7; 3], reference_probe);
        blank_block(&mut current, 0..=2);
        let before = bits(&current);
        let grade = make_grade(DeflickerStabilize::Brightness, sampling, sampling, offset);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(false)
        );
        assert_eq!(bits(&current), before);

        // Curves requires the current midpoint window.
        let mut current = anchored_frame([0.2; 3], [0.5; 3], [0.8; 3], probe);
        let reference = anchored_frame([0.1; 3], [0.3; 3], [0.9; 3], reference_probe);
        blank_block(&mut current, 3..=5);
        let before = bits(&current);
        let grade = make_grade(DeflickerStabilize::Curves, sampling, sampling, offset);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(false)
        );
        assert_eq!(bits(&current), before);

        // Brightness ignores midpoint and white: their windows may be missing.
        let mut current = anchored_frame([0.25; 3], [0.0; 3], [0.0; 3], probe);
        let mut reference = anchored_frame([0.5; 3], [0.0; 3], [0.0; 3], reference_probe);
        blank_block(&mut current, 3..=8);
        blank_block(&mut reference, 3..=8);
        let grade = make_grade(DeflickerStabilize::Brightness, sampling, sampling, offset);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        assert_pixel_close(current[0], [0.6, 0.8, 1.0, 1.0]);

        // Levels ignores the midpoint: its window may be missing.
        let mut current = anchored_frame([0.2; 3], [0.0; 3], [0.8; 3], [0.25, 0.25, 0.25, 1.0]);
        let mut reference = anchored_frame([0.1; 3], [0.0; 3], [0.9; 3], reference_probe);
        blank_block(&mut current, 3..=5);
        blank_block(&mut reference, 3..=5);
        let grade = make_grade(DeflickerStabilize::Levels, sampling, sampling, offset);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        assert_pixel_close(current[0], [0.166_666_67, 0.166_666_67, 0.166_666_67, 1.0]);
    }

    #[test]
    fn degenerate_anchors_leave_every_bit_unchanged() {
        let sampling = anchored_sampling();
        let offset = TimelineTime::NEGATIVE_ONE;
        let normal = anchors([0.1; 3], [0.3; 3], [0.9; 3]);
        let cases: [AnchorCase; 15] = [
            (
                DeflickerStabilize::Brightness,
                anchors([0.000_05; 3], [0.4; 3], [0.7; 3]),
                anchors([0.5; 3], [0.4; 3], [0.7; 3]),
                "brightness: current luma below 1e-4",
            ),
            (
                DeflickerStabilize::Brightness,
                anchors([0.2; 3], [0.4; 3], [0.7; 3]),
                anchors([0.0; 3], [0.4; 3], [0.7; 3]),
                "brightness: reference luma below 1e-4",
            ),
            (
                DeflickerStabilize::Brightness,
                anchors([0.05; 3], [0.4; 3], [0.7; 3]),
                anchors([0.4; 3], [0.4; 3], [0.7; 3]),
                "brightness: gain above 4",
            ),
            (
                DeflickerStabilize::Brightness,
                anchors([0.4; 3], [0.4; 3], [0.7; 3]),
                anchors([0.05; 3], [0.4; 3], [0.7; 3]),
                "brightness: gain below 0.25",
            ),
            (
                DeflickerStabilize::Levels,
                anchors([0.2, 0.2, 0.8], [0.5; 3], [0.8, 0.8, 0.2]),
                normal,
                "levels: one reversed current channel rejects the frame",
            ),
            (
                DeflickerStabilize::Levels,
                anchors([0.2; 3], [0.5; 3], [0.8; 3]),
                anchors([0.9; 3], [0.5; 3], [0.1; 3]),
                "levels: reversed reference span",
            ),
            (
                DeflickerStabilize::Levels,
                anchors([0.5; 3], [0.5; 3], [0.503; 3]),
                normal,
                "levels: current span not strictly above 1/255",
            ),
            (
                DeflickerStabilize::Levels,
                anchors([0.2; 3], [0.5; 3], [0.3; 3]),
                normal,
                "levels: slope above 4",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.19; 3], [0.8; 3]),
                normal,
                "curves: midpoint below the current black anchor",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.200_1; 3], [0.8; 3]),
                normal,
                "curves: current midpoint too close to black",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.5; 3], [0.8; 3]),
                anchors([0.1; 3], [0.899_5; 3], [0.9; 3]),
                "curves: reference midpoint too close to white",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.5; 3], [0.8; 3]),
                anchors([0.1; 3], [0.103_125; 3], [0.9; 3]),
                "curves: gamma above 4",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.218; 3], [0.8; 3]),
                anchors([0.1; 3], [0.5; 3], [0.9; 3]),
                "curves: gamma below 0.25",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.5; 3], [0.203; 3]),
                normal,
                "curves: levels validity is required first",
            ),
            (
                DeflickerStabilize::Curves,
                anchors([0.2; 3], [0.85; 3], [0.8; 3]),
                normal,
                "curves: midpoint above the current white anchor",
            ),
        ];
        for (stabilize, current_anchors, reference_anchors, label) in cases {
            let mut current = anchored_frame(
                current_anchors[0],
                current_anchors[1],
                current_anchors[2],
                [0.3, 0.4, 0.5, 1.0],
            );
            let reference = anchored_frame(
                reference_anchors[0],
                reference_anchors[1],
                reference_anchors[2],
                [0.6, 0.5, 0.4, 1.0],
            );
            let before = bits(&current);
            let grade = make_grade(stabilize, sampling, sampling, offset);
            assert_eq!(
                run_quiet(
                    &mut current,
                    Some(&reference),
                    TEST_WIDTH,
                    TEST_HEIGHT,
                    &grade
                ),
                Ok(false),
                "{label}"
            );
            assert_eq!(bits(&current), before, "{label}: bits must be unchanged");
        }
    }

    #[test]
    fn brightness_applies_reference_luma_gain() {
        let sampling = anchored_sampling();
        let grade = make_grade(
            DeflickerStabilize::Brightness,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let mut current = anchored_frame([0.25; 3], [0.45; 3], [0.70; 3], [0.1, 0.3, 0.6, 1.0]);
        let reference = anchored_frame([0.50; 3], [0.45; 3], [0.70; 3], [0.6, 0.6, 0.6, 1.0]);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        // Y_R / Y_C = 0.5 / 0.25 = 2 (the coefficients cancel for neutral grey).
        assert_pixel_close(current[0], [0.2, 0.6, 1.0, 1.0]);
        assert_pixel_close(current[36], [0.2, 0.6, 1.0, 1.0]);
        assert_pixel_close(current[9], [0.5, 0.5, 0.5, 1.0]);

        // Midpoint and white controls are unused by brightness: changing both
        // sample windows must not change a single output bit, but does change
        // the semantic fingerprint.
        let alternate_sampling = make_sampling([1.0, 2.0], [2.0, 4.0], [8.0, 1.0], 1.0);
        let alternate_grade = make_grade(
            DeflickerStabilize::Brightness,
            alternate_sampling,
            alternate_sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let mut alternate = anchored_frame([0.25; 3], [0.45; 3], [0.70; 3], [0.1, 0.3, 0.6, 1.0]);
        assert_eq!(
            run_quiet(
                &mut alternate,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &alternate_grade
            ),
            Ok(true)
        );
        assert_eq!(bits(&alternate), bits(&current));
        assert_ne!(
            alternate_grade.semantic_fingerprint(),
            grade.semantic_fingerprint()
        );
    }

    #[test]
    fn levels_applies_per_channel_affine_map() {
        let sampling = anchored_sampling();
        let grade = make_grade(
            DeflickerStabilize::Levels,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let current_black = [0.2, 0.1, 0.0];
        let current_midpoint = [0.4, 0.2, 0.5];
        let current_white = [0.6, 0.3, 1.0];
        let reference_black = [0.1, 0.2, 0.0];
        let reference_midpoint = [0.4, 0.2, 0.5];
        let reference_white = [0.9, 0.5, 1.0];
        let mut current = anchored_frame(
            current_black,
            current_midpoint,
            current_white,
            [0.25, 0.25, 0.25, 1.0],
        );
        let reference = anchored_frame(
            reference_black,
            reference_midpoint,
            reference_white,
            [0.5, 0.5, 0.5, 1.0],
        );
        current[36] = [0.1, 0.2, 0.6, 1.0];
        current[37] = [0.5, 0.5, 0.5, 1.0];
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        // R: a = 0.8 / 0.4 = 2, b = 0.1 - 2 * 0.2 = -0.3
        // G: a = 0.3 / 0.2 = 1.5, b = 0.2 - 1.5 * 0.1 = 0.05
        // B: a = 1.0 / 1.0 = 1, b = 0
        assert_pixel_close(current[0], [0.2, 0.425, 0.25, 1.0]);
        assert_pixel_close(current[36], [0.0, 0.35, 0.6, 1.0]);
        assert_pixel_close(current[37], [0.7, 0.8, 0.5, 1.0]);
        assert_pixel_close(current[9], [0.1, 0.2, 0.0, 1.0]);
        assert_pixel_close(current[15], [0.9, 0.5, 1.0, 1.0]);

        // Midpoint is unused by levels: moving its window changes the
        // fingerprint but not one output bit.
        let alternate_sampling = make_sampling([1.0, 2.0], [3.5, 2.0], [7.0, 2.0], 1.0);
        let alternate_grade = make_grade(
            DeflickerStabilize::Levels,
            alternate_sampling,
            alternate_sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let mut alternate = anchored_frame(
            current_black,
            current_midpoint,
            current_white,
            [0.25, 0.25, 0.25, 1.0],
        );
        alternate[36] = [0.1, 0.2, 0.6, 1.0];
        alternate[37] = [0.5, 0.5, 0.5, 1.0];
        assert_eq!(
            run_quiet(
                &mut alternate,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &alternate_grade
            ),
            Ok(true)
        );
        assert_eq!(bits(&alternate), bits(&current));
        assert_ne!(
            alternate_grade.semantic_fingerprint(),
            grade.semantic_fingerprint()
        );
    }

    #[test]
    fn curves_applies_power_curve_from_three_anchors() {
        let sampling = anchored_sampling();
        let grade = make_grade(
            DeflickerStabilize::Curves,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let mut current = anchored_frame([0.2; 3], [0.5; 3], [0.8; 3], [0.2, 0.5, 0.8, 1.0]);
        let reference = anchored_frame([0.1; 3], [0.3; 3], [0.9; 3], [0.6, 0.6, 0.6, 1.0]);
        current[36] = [0.0, 1.0, 0.35, 1.0];
        current[37] = [0.65, 0.4, 0.2, 0.5];
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        // a = 0.8/0.6 = 4/3 valid; u = (0.5-0.2)/0.6 = 0.5,
        // v = (0.3-0.1)/0.8 = 0.25, gamma = ln(0.25)/ln(0.5) = 2.
        // t = clamp((x - 0.2)/0.6, 0, 1); out = 0.1 + 0.8 * t^2.
        assert_pixel_close(current[0], [0.1, 0.3, 0.9, 1.0]);
        assert_pixel_close(current[36], [0.1, 0.9, 0.15, 1.0]);
        assert_pixel_close(current[37], [0.55, 0.188_888_9, 0.1, 0.5]);
        assert_pixel_close(current[9], [0.1, 0.1, 0.1, 1.0]);
        assert_pixel_close(current[15], [0.9, 0.9, 0.9, 1.0]);
    }

    #[test]
    fn alpha_and_texture_guard_and_output_clamp() {
        let sampling = anchored_sampling();
        let grade = make_grade(
            DeflickerStabilize::Brightness,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let mut current = anchored_frame([0.25; 3], [0.45; 3], [0.70; 3], [0.25, 0.25, 0.25, 1.0]);
        let reference = anchored_frame([0.50; 3], [0.45; 3], [0.70; 3], [0.5, 0.5, 0.5, 1.0]);
        let protected = [
            [0.9, 0.9, 0.9, 0.0],
            [0.9, 0.9, 0.9, -0.5],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 1.0],
            [0.5, 0.5, f32::NEG_INFINITY, 1.0],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, f32::INFINITY],
            [f32::NAN, 0.5, 0.5, 0.0],
        ];
        for (index, pixel) in protected.into_iter().enumerate() {
            current[index] = pixel;
        }
        current[8] = [0.25, 0.5, 0.75, 0.25];
        current[36] = [1.5, -0.25, 0.4, 0.5];
        current[37] = [0.4, 0.4, 0.4, 2.0];
        let before = bits(&current);
        assert_eq!(
            run_quiet(
                &mut current,
                Some(&reference),
                TEST_WIDTH,
                TEST_HEIGHT,
                &grade
            ),
            Ok(true)
        );
        let after = bits(&current);
        for index in 0..protected.len() {
            assert_eq!(
                after[index], before[index],
                "protected pixel {index} must stay bit-identical"
            );
        }
        // Semi-transparent pixels are transformed, keep alpha, and clamp.
        assert_pixel_close(current[8], [0.5, 1.0, 1.0, 0.25]);
        assert_pixel_close(current[36], [1.0, 0.0, 0.8, 0.5]);
        // Finite alpha above one is preserved verbatim; its RGB is clamped.
        assert_pixel_close(current[37], [0.8, 0.8, 0.8, 2.0]);
        // Opaque anchor blocks are transformed as well.
        assert_pixel_close(current[9], [0.5, 0.5, 0.5, 1.0]);
    }

    #[test]
    fn checkpoints_cancel_before_commit_and_extents_are_checked() {
        let sampling = make_sampling([0.0; 2], [0.0; 2], [0.0; 2], 1.0);
        let grade = make_grade(
            DeflickerStabilize::Brightness,
            sampling,
            sampling,
            TimelineTime::NEGATIVE_ONE,
        );
        let source = vec![[0.2, 0.2, 0.2, 1.0]; 8193];
        let reference = vec![[0.4, 0.4, 0.4, 1.0]; 8193];
        let original = bits(&source);

        // 1 initial poll + one poll per 4096-pixel chunk = 4 polls for 8193 px.
        // No checkpoint is issued once the commit sweep starts.
        for cancel_at in 1..=4_usize {
            let mut frame = source.clone();
            let mut calls = 0_usize;
            let mut checkpoint = || {
                calls += 1;
                if calls == cancel_at {
                    Err(calls)
                } else {
                    Ok(())
                }
            };
            let result = deflicker_frame_with_reference_f32(
                &mut frame,
                Some(&reference),
                8193,
                1,
                &grade,
                &mut checkpoint,
            );
            assert_eq!(result, Err(DeflickerControlledError::Checkpoint(cancel_at)));
            assert_eq!(calls, cancel_at);
            assert_eq!(
                bits(&frame),
                original,
                "cancel at checkpoint {cancel_at} must leave every bit unchanged"
            );
        }

        let mut frame = source;
        let mut calls = 0_usize;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), usize>(())
        };
        let changed = deflicker_frame_with_reference_f32(
            &mut frame,
            Some(&reference),
            8193,
            1,
            &grade,
            &mut checkpoint,
        )
        .expect("valid frame");
        assert!(changed);
        assert_eq!(calls, 4);
        assert_pixel_close(frame[0], [0.4, 0.4, 0.4, 1.0]);
        assert_pixel_close(frame[4096], [0.4, 0.4, 0.4, 1.0]);
        assert_pixel_close(frame[8192], [0.4, 0.4, 0.4, 1.0]);

        // Extent mismatches are typed and reported before any checkpoint poll.
        let mut short = vec![[0.2, 0.2, 0.2, 1.0]; 3];
        let mut calls = 0_u32;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), u32>(())
        };
        let result =
            deflicker_frame_with_reference_f32(&mut short, None, 2, 2, &grade, &mut checkpoint);
        assert_eq!(
            result,
            Err(DeflickerControlledError::ExtentMismatch { expected: 4, actual: 3 })
        );
        assert_eq!(calls, 0);

        let mut full = vec![[0.2, 0.2, 0.2, 1.0]; 4];
        let short_reference = vec![[0.4, 0.4, 0.4, 1.0]; 3];
        let mut calls = 0_u32;
        let mut checkpoint = || {
            calls += 1;
            Ok::<(), u32>(())
        };
        let result = deflicker_frame_with_reference_f32(
            &mut full,
            Some(&short_reference),
            2,
            2,
            &grade,
            &mut checkpoint,
        );
        assert_eq!(
            result,
            Err(DeflickerControlledError::ExtentMismatch { expected: 4, actual: 3 })
        );
        assert_eq!(calls, 0);
    }
}
