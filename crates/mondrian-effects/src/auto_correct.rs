//! Full-frame CPU Float32 automatic color/contrast correction (`builtin.auto_correct`).
//!
//! The operator is a whole-frame CPU effect: one sweep builds three quantized
//! histograms over eligible straight-alpha pixels, then a second sweep applies
//! per-channel trimmed levels, an optional neutral-midtone balance and a mix with
//! the original. The statistics are quantized but the image arithmetic is not:
//! the continuous Float32 samples are mapped through the selected tone curves.
//! No full-frame scratch plane is allocated.

use std::hash::{Hash, Hasher};

/// Lowest authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Highest authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING: f32 = 10.0;
/// Default authored temporal smoothing, in seconds.
pub const AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING: f32 = 0.0;
/// Lowest authored scene-detection value.
pub const AUTO_CORRECT_MIN_SCENE_DETECTION: f32 = 0.0;
/// Highest authored scene-detection value.
pub const AUTO_CORRECT_MAX_SCENE_DETECTION: f32 = 1.0;
/// Default authored scene-detection value.
pub const AUTO_CORRECT_DEFAULT_SCENE_DETECTION: f32 = 0.0;
/// Lowest authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MIN_TRIM_BLACK: f32 = 0.0;
/// Highest authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MAX_TRIM_BLACK: f32 = 10.0;
/// Default authored black trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_DEFAULT_TRIM_BLACK: f32 = 0.1;
/// Lowest authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MIN_TRIM_WHITE: f32 = 0.0;
/// Highest authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_MAX_TRIM_WHITE: f32 = 10.0;
/// Default authored white trimming, in percent of eligible pixels.
pub const AUTO_CORRECT_DEFAULT_TRIM_WHITE: f32 = 0.1;
/// Lowest authored neutral-midtone strength.
pub const AUTO_CORRECT_MIN_NEUTRAL_MIDTONES: f32 = 0.0;
/// Highest authored neutral-midtone strength.
pub const AUTO_CORRECT_MAX_NEUTRAL_MIDTONES: f32 = 1.0;
/// Default authored neutral-midtone strength.
pub const AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES: f32 = 0.0;
/// Lowest authored blend percentage: the original contributes nothing.
pub const AUTO_CORRECT_MIN_BLEND_WITH_ORIGINAL: f32 = 0.0;
/// Highest authored blend percentage: the original is returned unchanged.
pub const AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL: f32 = 100.0;
/// Default authored blend percentage: the full corrected result.
pub const AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL: f32 = 0.0;

/// Pixels between cancellation checkpoints while scanning the frame.
const CHECKPOINT_STRIDE: usize = 16_384;

/// Why an [`AutoCorrectGrade`] or its execution was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AutoCorrectError {
    /// A named authored field is not finite.
    #[error("auto correct {0} must be finite")]
    NonFinite(&'static str),
    /// A named authored field is outside its inclusive authored range.
    #[error("auto correct {0} is outside its authored range")]
    OutOfRange(&'static str),
    /// This build has no temporal smoothing implementation; nonzero values fail closed.
    #[error("auto correct temporal smoothing is not supported; set 瞬时平滑（秒） to 0")]
    TemporalSmoothingUnsupported,
    /// This build has no scene-history implementation; nonzero values fail closed.
    #[error("auto correct scene detection is not supported; set 场景检测 to 0")]
    SceneDetectionUnsupported,
}

/// Authorable parameters of one `builtin.auto_correct` node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoCorrectGrade {
    temporal_smoothing_seconds: f32,
    scene_detection: f32,
    trim_black: f32,
    trim_white: f32,
    neutral_midtones: f32,
    blend_with_original: f32,
}

impl AutoCorrectGrade {
    /// Builds a grade, validating every authored field but not execution support.
    ///
    /// `temporal_smoothing` and `scene_detection` remain valid authored state;
    /// [`Self::execution_admission`] rejects their nonzero values at execution.
    pub fn new(
        temporal_smoothing_seconds: f32,
        scene_detection: f32,
        trim_black: f32,
        trim_white: f32,
        neutral_midtones: f32,
        blend_with_original: f32,
    ) -> Result<Self, AutoCorrectError> {
        Ok(Self {
            temporal_smoothing_seconds: validate_field(
                temporal_smoothing_seconds,
                "temporal_smoothing",
                AUTO_CORRECT_MIN_TEMPORAL_SMOOTHING,
                AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING,
            )?,
            scene_detection: validate_field(
                scene_detection,
                "scene_detection",
                AUTO_CORRECT_MIN_SCENE_DETECTION,
                AUTO_CORRECT_MAX_SCENE_DETECTION,
            )?,
            trim_black: validate_field(
                trim_black,
                "trim_black",
                AUTO_CORRECT_MIN_TRIM_BLACK,
                AUTO_CORRECT_MAX_TRIM_BLACK,
            )?,
            trim_white: validate_field(
                trim_white,
                "trim_white",
                AUTO_CORRECT_MIN_TRIM_WHITE,
                AUTO_CORRECT_MAX_TRIM_WHITE,
            )?,
            neutral_midtones: validate_field(
                neutral_midtones,
                "neutral_midtones",
                AUTO_CORRECT_MIN_NEUTRAL_MIDTONES,
                AUTO_CORRECT_MAX_NEUTRAL_MIDTONES,
            )?,
            blend_with_original: validate_field(
                blend_with_original,
                "blend_with_original",
                AUTO_CORRECT_MIN_BLEND_WITH_ORIGINAL,
                AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL,
            )?,
        })
    }

    /// The authored temporal smoothing in seconds.
    #[must_use]
    pub const fn temporal_smoothing_seconds(self) -> f32 {
        self.temporal_smoothing_seconds
    }

    /// The authored scene-detection strength.
    #[must_use]
    pub const fn scene_detection(self) -> f32 {
        self.scene_detection
    }

    /// Black trimming as a percentage of eligible pixels.
    #[must_use]
    pub const fn trim_black(self) -> f32 {
        self.trim_black
    }

    /// White trimming as a percentage of eligible pixels.
    #[must_use]
    pub const fn trim_white(self) -> f32 {
        self.trim_white
    }

    /// The neutral-midtone balance strength.
    #[must_use]
    pub const fn neutral_midtones(self) -> f32 {
        self.neutral_midtones
    }

    /// The percentage of the original mixed back into the corrected result.
    #[must_use]
    pub const fn blend_with_original(self) -> f32 {
        self.blend_with_original
    }

    /// Whether this grade is a static identity for every possible input.
    ///
    /// Only a 100% original blend is a universal identity. Other grades may
    /// dynamically leave a particular frame unchanged, but they still need the
    /// operator to examine that frame.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.blend_with_original == AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL
    }

    /// Checks that this build can execute the authored grade.
    ///
    /// Temporal smoothing and scene detection are schema-visible but not
    /// implemented in this stateless operator. They fail closed, in that order,
    /// before any identity shortcut or pixel mutation.
    pub fn execution_admission(&self) -> Result<(), AutoCorrectError> {
        if self.temporal_smoothing_seconds != AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING {
            return Err(AutoCorrectError::TemporalSmoothingUnsupported);
        }
        if self.scene_detection != AUTO_CORRECT_DEFAULT_SCENE_DETECTION {
            return Err(AutoCorrectError::SceneDetectionUnsupported);
        }
        Ok(())
    }

    /// Hashes the full authored grade identity, including unsupported temporal fields.
    pub fn hash_signature<H: Hasher>(&self, state: &mut H) {
        self.temporal_smoothing_seconds.to_bits().hash(state);
        self.scene_detection.to_bits().hash(state);
        self.trim_black.to_bits().hash(state);
        self.trim_white.to_bits().hash(state);
        self.neutral_midtones.to_bits().hash(state);
        self.blend_with_original.to_bits().hash(state);
    }
}

impl Default for AutoCorrectGrade {
    fn default() -> Self {
        Self {
            temporal_smoothing_seconds: AUTO_CORRECT_DEFAULT_TEMPORAL_SMOOTHING,
            scene_detection: AUTO_CORRECT_DEFAULT_SCENE_DETECTION,
            trim_black: AUTO_CORRECT_DEFAULT_TRIM_BLACK,
            trim_white: AUTO_CORRECT_DEFAULT_TRIM_WHITE,
            neutral_midtones: AUTO_CORRECT_DEFAULT_NEUTRAL_MIDTONES,
            blend_with_original: AUTO_CORRECT_DEFAULT_BLEND_WITH_ORIGINAL,
        }
    }
}

impl Hash for AutoCorrectGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_signature(state);
    }
}

fn validate_field(
    value: f32,
    field: &'static str,
    min: f32,
    max: f32,
) -> Result<f32, AutoCorrectError> {
    if !value.is_finite() {
        return Err(AutoCorrectError::NonFinite(field));
    }
    if !(min..=max).contains(&value) {
        return Err(AutoCorrectError::OutOfRange(field));
    }
    // Keep negative zero from producing a different content signature than the
    // exact zero endpoint.
    Ok(if value == 0.0 { 0.0 } else { value })
}

/// A pixel contributes to the global statistics iff its straight alpha is
/// finite and positive and its three colour samples are all finite.
fn is_eligible(pixel: &[f32; 4]) -> bool {
    pixel[3].is_finite()
        && pixel[3] > 0.0
        && pixel[0].is_finite()
        && pixel[1].is_finite()
        && pixel[2].is_finite()
}

/// The authored 8-bit level `round(clamp(value, 0, 1) * 255)`.
fn quantize(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Smallest occupied bin for a zero black trim, otherwise the smallest bin
/// whose cumulative count reaches the requested percentage of eligible pixels.
fn lower_trim_bin(histogram: &[u64; 256], count: u64, trim_black: f32) -> u8 {
    if trim_black == 0.0 {
        return histogram.iter().position(|sample_count| *sample_count > 0).unwrap_or(0) as u8;
    }
    let target = f64::from(trim_black) / 100.0 * count as f64;
    let mut cumulative = 0_u64;
    let mut selected = 255_usize;
    for (bin, sample_count) in histogram.iter().enumerate() {
        cumulative += *sample_count;
        if cumulative as f64 >= target {
            selected = bin;
            break;
        }
    }
    selected as u8
}

/// Largest occupied bin for a zero white trim, otherwise the largest bin whose
/// descending tail first reaches the requested percentage of eligible pixels.
fn upper_trim_bin(histogram: &[u64; 256], count: u64, trim_white: f32) -> u8 {
    if trim_white == 0.0 {
        return histogram.iter().rposition(|sample_count| *sample_count > 0).unwrap_or(255) as u8;
    }
    let target = f64::from(trim_white) / 100.0 * count as f64;
    let mut tail = 0_u64;
    let mut selected = 0_usize;
    for (bin, sample_count) in histogram.iter().enumerate().rev() {
        tail += *sample_count;
        if tail as f64 >= target {
            selected = bin;
            break;
        }
    }
    selected as u8
}

/// Base levels stretch for one continuous Float32 sample, before neutralization.
fn base_curve_value(value: f32, lower: f32, upper: f32) -> f32 {
    let clamped = value.clamp(0.0, 1.0);
    if upper > lower {
        ((clamped - lower) / (upper - lower)).clamp(0.0, 1.0)
    } else {
        clamped
    }
}

/// Base levels stretch evaluated at a quantized bin centre for statistics.
fn base_curve_stat(histogram_bin: usize, lower: f32, upper: f32) -> f64 {
    let value = histogram_bin as f64 / 255.0;
    if upper > lower {
        let lower = f64::from(lower);
        let upper = f64::from(upper);
        ((value - lower) / (upper - lower)).clamp(0.0, 1.0)
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// Stability clamp for the full-strength midtone gamma ratio.
fn clamp_gamma_raw(raw_gamma: f64) -> f64 {
    raw_gamma.clamp(0.25, 4.0)
}

/// Computes the per-channel midtone gamma exponents. Returns all ones when the
/// neutral layer is disabled, has no midtone support, or anchors are equal.
fn midtone_gammas(
    histograms: &[[u64; 256]; 3],
    lower: [f32; 3],
    upper: [f32; 3],
    strength: f32,
) -> [f64; 3] {
    let mut log_anchors = [0.0_f64; 3];
    let mut supported = true;
    for channel in 0..3 {
        let histogram = &histograms[channel];
        let mut weight_total = 0.0_f64;
        let mut weighted_log = 0.0_f64;
        for (bin, sample_count) in histogram.iter().enumerate() {
            if *sample_count == 0 {
                continue;
            }
            let t = base_curve_stat(bin, lower[channel], upper[channel]);
            let weight = 4.0 * t * (1.0 - t);
            if weight > 0.0 {
                let count = *sample_count as f64;
                weight_total += count * weight;
                weighted_log += count * weight * t.ln();
            }
        }
        if weight_total > 0.0 && weighted_log.is_finite() {
            let anchor = weighted_log / weight_total;
            if anchor.is_finite() {
                log_anchors[channel] = anchor;
                continue;
            }
        }
        supported = false;
        break;
    }
    if !supported {
        return [1.0; 3];
    }
    // Equal anchors are exactly neutral; bypass the power without relying on
    // floating-point division to rediscover that equality.
    if log_anchors[0] == log_anchors[1] && log_anchors[1] == log_anchors[2] {
        return [1.0; 3];
    }
    let mean_log = (log_anchors[0] + log_anchors[1] + log_anchors[2]) / 3.0;
    let strength = f64::from(strength);
    let mut gammas = [1.0_f64; 3];
    for channel in 0..3 {
        let raw_gamma = mean_log / log_anchors[channel];
        let clamped = clamp_gamma_raw(raw_gamma);
        gammas[channel] = 1.0 + strength * (clamped - 1.0);
    }
    gammas
}

/// Builds the 257-knot piecewise-linear transfer `t -> t^gamma`.
fn build_gamma_curve(gamma: f64) -> [f32; 257] {
    let mut curve = [0.0_f32; 257];
    for (index, knot) in curve.iter_mut().enumerate().skip(1).take(255) {
        *knot = ((index as f64) / 256.0).powf(gamma) as f32;
    }
    curve[256] = 1.0;
    curve
}

fn evaluate_gamma_curve(curve: &[f32; 257], t: f32) -> f32 {
    let scaled = t * 256.0;
    let index = (scaled.floor() as usize).min(255);
    let fraction = scaled - index as f32;
    curve[index] + (curve[index + 1] - curve[index]) * fraction
}

struct ChannelTone {
    lower: f32,
    upper: f32,
    gamma_curve: Option<[f32; 257]>,
}

fn build_tones(
    histograms: &[[u64; 256]; 3],
    count: u64,
    grade: &AutoCorrectGrade,
) -> [ChannelTone; 3] {
    let mut lower = [0.0_f32; 3];
    let mut upper = [1.0_f32; 3];
    for channel in 0..3 {
        let lower_bin = lower_trim_bin(&histograms[channel], count, grade.trim_black());
        let upper_bin = upper_trim_bin(&histograms[channel], count, grade.trim_white());
        lower[channel] = lower_bin as f32 / 255.0;
        upper[channel] = upper_bin as f32 / 255.0;
    }
    let gammas = if grade.neutral_midtones() > 0.0 {
        midtone_gammas(histograms, lower, upper, grade.neutral_midtones())
    } else {
        [1.0; 3]
    };
    [0, 1, 2].map(|channel| ChannelTone {
        lower: lower[channel],
        upper: upper[channel],
        gamma_curve: if gammas[channel] == 1.0 {
            None
        } else {
            Some(build_gamma_curve(gammas[channel]))
        },
    })
}

/// Error from the cancellable Auto Correct adapter, preserving both failure kinds.
#[derive(Debug)]
pub(crate) enum AutoCorrectControlledError<E> {
    /// Domain or execution admission failed before any pixel was changed.
    AutoCorrect(AutoCorrectError),
    /// The caller's cancellation checkpoint failed.
    Checkpoint(E),
}

/// Applies Auto Correct to a complete frame, yielding to `checkpoint` between chunks.
///
/// The caller must pass the complete raster: both histograms and mapping are global.
/// On error the working raster may be partially mutated; callers must not publish it.
pub(crate) fn apply_auto_correct_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: &AutoCorrectGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, AutoCorrectControlledError<E>> {
    grade.execution_admission().map_err(AutoCorrectControlledError::AutoCorrect)?;
    if grade.is_identity() {
        return Ok(false);
    }

    let mut histograms = [[0_u64; 256]; 3];
    let mut eligible_count = 0_u64;
    for chunk in pixels.chunks(CHECKPOINT_STRIDE) {
        checkpoint().map_err(AutoCorrectControlledError::Checkpoint)?;
        for pixel in chunk {
            if !is_eligible(pixel) {
                continue;
            }
            eligible_count += 1;
            for channel in 0..3 {
                histograms[channel][quantize(pixel[channel]) as usize] += 1;
            }
        }
    }
    if eligible_count == 0 {
        return Ok(false);
    }

    let tones = build_tones(&histograms, eligible_count, grade);
    let blend = grade.blend_with_original() / 100.0;
    let mut changed = false;
    for chunk in pixels.chunks_mut(CHECKPOINT_STRIDE) {
        checkpoint().map_err(AutoCorrectControlledError::Checkpoint)?;
        for pixel in chunk {
            if !is_eligible(pixel) {
                continue;
            }
            let original = [pixel[0], pixel[1], pixel[2]];
            let mut corrected = [0.0_f32; 3];
            for channel in 0..3 {
                let tone = &tones[channel];
                let t = base_curve_value(original[channel], tone.lower, tone.upper);
                let y = match &tone.gamma_curve {
                    Some(curve) => evaluate_gamma_curve(curve, t),
                    None => t,
                };
                let z = if blend == 0.0 {
                    y
                } else if blend == 1.0 {
                    original[channel]
                } else {
                    let inverse = 1.0 - blend;
                    inverse * y + blend * original[channel]
                };
                corrected[channel] = z;
            }
            for channel in 0..3 {
                changed |= corrected[channel].to_bits() != original[channel].to_bits();
                pixel[channel] = corrected[channel];
            }
        }
    }
    Ok(changed)
}

/// Applies a grade to the complete raster, with no cancellation point.
///
/// Returns the typed admission error before touching any pixel when unsupported
/// temporal or scene state is present. Otherwise the returned flag is true iff
/// at least one output RGB bit changed.
pub fn auto_correct_frame_f32(
    pixels: &mut [[f32; 4]],
    grade: &AutoCorrectGrade,
) -> Result<bool, AutoCorrectError> {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    match apply_auto_correct_f32_controlled(pixels, grade, &mut checkpoint) {
        Ok(changed) => Ok(changed),
        Err(AutoCorrectControlledError::AutoCorrect(error)) => Err(error),
        Err(AutoCorrectControlledError::Checkpoint(never)) => match never {},
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    fn grade(values: [f32; 6]) -> AutoCorrectGrade {
        AutoCorrectGrade::new(
            values[0], values[1], values[2], values[3], values[4], values[5],
        )
        .expect("test grade must be valid")
    }

    fn with_field(index: usize, value: f32) -> Result<AutoCorrectGrade, AutoCorrectError> {
        let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 0.0];
        values[index] = value;
        AutoCorrectGrade::new(
            values[0], values[1], values[2], values[3], values[4], values[5],
        )
    }

    fn hash_of(grade: AutoCorrectGrade) -> u64 {
        let mut hasher = DefaultHasher::new();
        grade.hash(&mut hasher);
        hasher.finish()
    }

    fn bits(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }

    fn apply(pixels: &[[f32; 4]], grade: &AutoCorrectGrade) -> (Vec<[f32; 4]>, bool) {
        let mut out = pixels.to_vec();
        let changed = auto_correct_frame_f32(&mut out, grade).expect("supported grade");
        (out, changed)
    }

    fn bin_center(bin: usize) -> f32 {
        bin as f32 / 255.0
    }

    fn level(value: f32) -> f32 {
        quantize(value) as f32 / 255.0
    }

    fn pixels_with_counts(entries: &[(usize, usize)]) -> Vec<[f32; 4]> {
        let mut frame = Vec::new();
        for (bin, count) in entries {
            let value = bin_center(*bin);
            for _ in 0..*count {
                frame.push([value, value, value, 1.0]);
            }
        }
        frame
    }

    fn all_finite_in_unit_range(pixel: [f32; 4]) -> bool {
        pixel[..3]
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0 && *value <= 1.0)
    }

    #[test]
    fn k01_default_grade_has_exact_values_normalized_zeros_and_canonical_hash() {
        let default = AutoCorrectGrade::default();
        assert_eq!(
            default.temporal_smoothing_seconds().to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(default.scene_detection().to_bits(), 0.0_f32.to_bits());
        assert_eq!(default.trim_black(), 0.1);
        assert_eq!(default.trim_white(), 0.1);
        assert_eq!(default.neutral_midtones().to_bits(), 0.0_f32.to_bits());
        assert_eq!(default.blend_with_original().to_bits(), 0.0_f32.to_bits());
        assert!(!default.is_identity());
        assert_eq!(default, grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]));

        let negative_zeros = AutoCorrectGrade::new(-0.0, -0.0, 0.0, 0.0, -0.0, -0.0)
            .expect("signed zeros are in-domain");
        assert_eq!(negative_zeros.temporal_smoothing_seconds().to_bits(), 0);
        assert_eq!(negative_zeros.scene_detection().to_bits(), 0);
        assert_eq!(negative_zeros.trim_black().to_bits(), 0);
        assert_eq!(negative_zeros.trim_white().to_bits(), 0);
        assert_eq!(negative_zeros.neutral_midtones().to_bits(), 0);
        assert_eq!(negative_zeros.blend_with_original().to_bits(), 0);
        assert_eq!(negative_zeros, grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));

        let mut expected = DefaultHasher::new();
        for field in [
            default.temporal_smoothing_seconds(),
            default.scene_detection(),
            default.trim_black(),
            default.trim_white(),
            default.neutral_midtones(),
            default.blend_with_original(),
        ] {
            field.to_bits().hash(&mut expected);
        }
        assert_eq!(hash_of(default), expected.finish());
        assert_eq!(
            hash_of(default),
            hash_of(grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]))
        );
    }

    #[test]
    fn k02_all_six_domain_endpoints_are_accepted_and_retained() {
        let endpoints = [
            (0, 0.0_f32, AUTO_CORRECT_MAX_TEMPORAL_SMOOTHING),
            (1, 0.0_f32, AUTO_CORRECT_MAX_SCENE_DETECTION),
            (2, 0.0_f32, AUTO_CORRECT_MAX_TRIM_BLACK),
            (3, 0.0_f32, AUTO_CORRECT_MAX_TRIM_WHITE),
            (4, 0.0_f32, AUTO_CORRECT_MAX_NEUTRAL_MIDTONES),
            (5, 0.0_f32, AUTO_CORRECT_MAX_BLEND_WITH_ORIGINAL),
        ];
        for (index, low, high) in endpoints {
            let low_grade = with_field(index, low).expect("lower endpoint");
            let high_grade = with_field(index, high).expect("upper endpoint");
            let low_fields = [
                low_grade.temporal_smoothing_seconds(),
                low_grade.scene_detection(),
                low_grade.trim_black(),
                low_grade.trim_white(),
                low_grade.neutral_midtones(),
                low_grade.blend_with_original(),
            ];
            let high_fields = [
                high_grade.temporal_smoothing_seconds(),
                high_grade.scene_detection(),
                high_grade.trim_black(),
                high_grade.trim_white(),
                high_grade.neutral_midtones(),
                high_grade.blend_with_original(),
            ];
            assert_eq!(low_fields[index], low);
            assert_eq!(high_fields[index], high);
            assert_eq!(low_fields[index].to_bits(), 0);
        }
        let identity = AutoCorrectGrade::new(0.0, 0.0, 0.0, 0.0, 0.0, 100.0)
            .expect("full original blend is valid");
        assert!(identity.is_identity());
    }

    #[test]
    fn k03_each_field_rejects_nonfinite_and_adjacent_out_of_range_values() {
        let names = [
            "temporal_smoothing",
            "scene_detection",
            "trim_black",
            "trim_white",
            "neutral_midtones",
            "blend_with_original",
        ];
        let bounds = [
            (0.0_f32, 10.0_f32),
            (0.0, 1.0),
            (0.0, 10.0),
            (0.0, 10.0),
            (0.0, 1.0),
            (0.0, 100.0),
        ];
        for (index, name) in names.iter().enumerate() {
            for nonfinite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let error = with_field(index, nonfinite).expect_err("nonfinite must fail");
                assert_eq!(error, AutoCorrectError::NonFinite(name));
                assert!(error.to_string().contains(name));
            }
            let (minimum, maximum) = bounds[index];
            let below = if minimum == 0.0 {
                -f32::MIN_POSITIVE
            } else {
                minimum - 0.01
            };
            let above = maximum + maximum.max(1.0) * 0.01;
            assert_eq!(
                with_field(index, below).expect_err("below minimum"),
                AutoCorrectError::OutOfRange(name)
            );
            assert_eq!(
                with_field(index, above).expect_err("above maximum"),
                AutoCorrectError::OutOfRange(name)
            );
            let error = with_field(index, above).expect_err("above maximum");
            assert!(error.to_string().contains(name));
        }
    }

    #[test]
    fn k04_hash_tracks_every_field_and_equates_equal_or_negative_zero_grades() {
        let base = AutoCorrectGrade::default();
        let variants = [
            grade([1.0, 0.0, 0.1, 0.1, 0.0, 0.0]),
            grade([0.0, 0.5, 0.1, 0.1, 0.0, 0.0]),
            grade([0.0, 0.0, 0.2, 0.1, 0.0, 0.0]),
            grade([0.0, 0.0, 0.1, 0.2, 0.0, 0.0]),
            grade([0.0, 0.0, 0.1, 0.1, 0.5, 0.0]),
            grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]),
        ];
        let mut hashes = std::collections::HashSet::new();
        assert!(hashes.insert(hash_of(base)));
        for variant in variants {
            assert_ne!(hash_of(base), hash_of(variant));
            assert!(hashes.insert(hash_of(variant)));
        }
        assert_eq!(
            hash_of(base),
            hash_of(grade([0.0, 0.0, 0.1, 0.1, 0.0, 0.0]))
        );
        assert_eq!(
            hash_of(AutoCorrectGrade::new(-0.0, -0.0, 0.0, 0.0, -0.0, -0.0).unwrap()),
            hash_of(grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
        );
        for index in 0..6 {
            let normalized = with_field(index, -0.0).expect("negative zero is valid");
            let fields = [
                normalized.temporal_smoothing_seconds(),
                normalized.scene_detection(),
                normalized.trim_black(),
                normalized.trim_white(),
                normalized.neutral_midtones(),
                normalized.blend_with_original(),
            ];
            assert_eq!(fields[index].to_bits(), 0);
        }
    }

    #[test]
    fn k05_no_eligible_pixels_leaves_every_bit_unchanged() {
        let frame = vec![
            [2.0, -3.0, 0.5, 0.0],
            [0.2, 0.4, 0.6, -1.0],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 1.0],
            [0.5, 0.5, f32::NEG_INFINITY, 1.0],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, f32::INFINITY],
        ];
        for blend in [0.0_f32, 50.0, 100.0] {
            let active = grade([0.0, 0.0, 10.0, 10.0, 1.0, blend]);
            let mut out = frame.clone();
            assert_eq!(auto_correct_frame_f32(&mut out, &active), Ok(false));
            for (actual, expected) in out.iter().zip(&frame) {
                assert_eq!(bits(*actual), bits(*expected));
            }
        }
    }

    #[test]
    fn k06_zero_trims_stretch_observed_extrema_and_keep_float_detail() {
        let original = vec![
            [0.05, 0.05, 0.05, 1.0],
            [0.25, 0.25, 0.25, 1.0],
            [0.501, 0.501, 0.501, 0.5],
            [0.5014, 0.5014, 0.5014, 0.75],
            [0.877, 0.877, 0.877, 0.25],
            [0.95, 0.95, 0.95, 1.0],
        ];
        let (out, changed) = apply(&original, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[5][0].to_bits(), 1.0_f32.to_bits());
        assert_eq!(out[5][3].to_bits(), 1.0_f32.to_bits());
        assert_ne!(bits(out[2]), bits(original[2]));
        assert_ne!(bits(out[3]), bits(original[3]));
        assert!(out[2][0] < out[3][0]);
        assert_eq!(quantize(original[2][0]), quantize(original[3][0]));
        assert_eq!(out[2][3].to_bits(), 0.5_f32.to_bits());
        assert_eq!(out[3][3].to_bits(), 0.75_f32.to_bits());
        assert_ne!(out[2][0].to_bits(), level(0.501).to_bits());
        assert_ne!(
            out[2][0].to_bits(),
            bin_center(quantize(0.501) as usize).to_bits()
        );
    }

    #[test]
    fn k07_trim_black_uses_percent_of_eligible_pixels_not_a_level_unit() {
        let frame = pixels_with_counts(&[
            (13, 5),
            (38, 5),
            (64, 10),
            (89, 10),
            (115, 20),
            (140, 10),
            (166, 10),
            (191, 10),
            (217, 10),
            (242, 10),
        ]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 10.0, 0.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[5][0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(out[9][0].to_bits(), 0.0_f32.to_bits());
        assert!(out[10][0] > 0.0 && out[10][0] < 1.0);
        assert!(out[80][0] > 0.0 && out[80][0] < 1.0);
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));

        let mut padded = frame.clone();
        padded.insert(0, [0.95, 0.05, 0.5, 0.0]);
        padded.push([0.0, 1.0, 0.0, -1.0]);
        let (padded_out, _) = apply(&padded, &active);
        for (original_index, padded_index) in (0..frame.len()).enumerate() {
            assert_eq!(
                bits(padded_out[padded_index + 1]),
                bits(out[original_index])
            );
        }
        assert_eq!(bits(padded_out[0]), bits([0.95, 0.05, 0.5, 0.0]));
        assert_eq!(
            bits(padded_out[padded.len() - 1]),
            bits([0.0, 1.0, 0.0, -1.0])
        );
    }

    #[test]
    fn k08_trim_white_uses_independent_descending_tail_rank() {
        let frame = pixels_with_counts(&[
            (13, 5),
            (38, 5),
            (64, 10),
            (89, 10),
            (115, 30),
            (140, 10),
            (166, 10),
            (191, 10),
            (217, 5),
            (242, 5),
        ]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 0.0, 10.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(out[0][0].to_bits(), 0.0_f32.to_bits());
        assert!(out[70][0] > 0.0 && out[70][0] < 1.0);
        assert_eq!(bits(out[90]), bits([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));

        let reversed: Vec<[f32; 4]> = frame.iter().rev().copied().collect();
        let (reverse_out, _) = apply(&reversed, &active);
        for index in 0..frame.len() {
            assert_eq!(bits(reverse_out[index]), bits(out[frame.len() - 1 - index]));
        }
    }

    #[test]
    fn k09_dominant_bin_ties_are_indivisible_and_order_independent() {
        let mut frame = Vec::new();
        for _ in 0..6 {
            let value = bin_center(100);
            frame.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(150);
            frame.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(220);
            frame.push([value, value, value, 1.0]);
        }
        let active = grade([0.0, 0.0, 10.0, 0.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        for pixel in &out[..6] {
            assert_eq!(pixel[0].to_bits(), 0.0_f32.to_bits());
        }
        for pixel in &out[6..8] {
            assert!(pixel[0] > 0.0 && pixel[0] < 1.0);
        }
        for pixel in &out[8..10] {
            assert_eq!(pixel[0], 1.0);
        }
        let reversed: Vec<[f32; 4]> = frame.iter().rev().copied().collect();
        let (reverse_out, _) = apply(&reversed, &active);
        for (index, pixel) in out.iter().enumerate() {
            assert_eq!(bits(reverse_out[frame.len() - 1 - index]), bits(*pixel));
        }

        let mut white_tie = vec![[bin_center(200), bin_center(200), bin_center(200), 1.0]; 6];
        for _ in 0..2 {
            let value = bin_center(100);
            white_tie.push([value, value, value, 1.0]);
        }
        for _ in 0..2 {
            let value = bin_center(10);
            white_tie.push([value, value, value, 1.0]);
        }
        let active_white = grade([0.0, 0.0, 0.0, 10.0, 0.0, 0.0]);
        let (white_out, _) = apply(&white_tie, &active_white);
        for pixel in &white_out[..6] {
            assert_eq!(bits(*pixel), bits([1.0, 1.0, 1.0, 1.0]));
        }
        for pixel in &white_out[6..8] {
            assert!(pixel[0] > 0.0 && pixel[0] < 1.0);
        }

        let mut protected = vec![[0.0, 0.0, 0.0, 1.0]; 6];
        for bin in [10, 100, 150, 240] {
            let value = bin_center(bin);
            protected.push([value, value, value, 1.0]);
        }
        let (protected_out, _) = apply(&protected, &active);
        for pixel in &protected_out[..6] {
            assert_eq!(bits(*pixel), bits([0.0, 0.0, 0.0, 1.0]));
        }
        assert!(protected_out[6][0] > 0.0 && protected_out[6][0] < 1.0);
        assert_eq!(protected_out[9][0], 1.0);
    }

    #[test]
    fn k10_per_channel_curve_is_monotone_clipped_and_retains_sub_bin_slope() {
        let frame = pixels_with_counts(&[(0, 5), (50, 5), (100, 80), (150, 5), (255, 5)]);
        assert_eq!(frame.len(), 100);
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.0, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        assert_eq!(bits(out[0]), bits([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(bits(out[5]), bits([0.0, 0.0, 0.0, 1.0]));
        let lower = bin_center(50);
        let upper = bin_center(150);
        let expected = ((bin_center(100) - lower) / (upper - lower)).clamp(0.0, 1.0);
        assert_eq!(out[10][0].to_bits(), expected.to_bits());
        assert!(out[10][0] > 0.0 && out[10][0] < 1.0);
        assert_eq!(bits(out[90]), bits([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(out[99]), bits([1.0, 1.0, 1.0, 1.0]));
        for index in 1..frame.len() {
            assert!(out[index][0] >= out[index - 1][0]);
        }

        let near = (50.0_f32 + 0.1) / 255.0;
        let near_more = (50.0_f32 + 0.4) / 255.0;
        assert_eq!(quantize(near), 50);
        assert_eq!(quantize(near_more), 50);
        let sub_bin = vec![
            [near, near, near, 1.0],
            [near_more, near_more, near_more, 1.0],
            [bin_center(200), bin_center(200), bin_center(200), 1.0],
        ];
        let (sub_out, _) = apply(&sub_bin, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert_ne!(sub_out[0][0].to_bits(), sub_out[1][0].to_bits());
        assert!(sub_out[0][0] < sub_out[1][0]);
        assert!(sub_out[0][0] > 0.0);

        // Per-channel independence: a flat red channel must not disable the
        // stretch of green and blue.
        let coloured = vec![[0.4, 0.2, 0.1, 1.0], [0.4, 0.8, 0.9, 1.0]];
        let (coloured_out, _) = apply(&coloured, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert_eq!(coloured_out[0][0].to_bits(), coloured[0][0].to_bits());
        assert_eq!(coloured_out[1][0].to_bits(), coloured[1][0].to_bits());
        assert_eq!(coloured_out[0][1].to_bits(), 0.0_f32.to_bits());
        assert_eq!(coloured_out[0][2].to_bits(), 0.0_f32.to_bits());
        assert_eq!(coloured_out[1][1].to_bits(), 1.0_f32.to_bits());
        assert!(coloured_out[1][2] > 0.0 && coloured_out[1][2] < 1.0);
    }

    #[test]
    fn k11_flat_inputs_have_identity_stretch_without_nan_for_every_combination() {
        let gray = vec![[0.42, 0.42, 0.42, 0.25]; 4];
        let colored = vec![[0.42, 0.3, 0.8, 0.25]; 4];
        for (black, white) in [(0.0_f32, 0.0_f32), (0.1, 0.1), (10.0, 10.0)] {
            for strength in [0.0_f32, 0.5, 1.0] {
                for blend in [0.0_f32, 50.0, 100.0] {
                    let active = grade([0.0, 0.0, black, white, strength, blend]);
                    let (gray_out, _) = apply(&gray, &active);
                    let (colored_out, _) = apply(&colored, &active);
                    for (actual, expected) in gray_out.iter().zip(&gray) {
                        assert!(all_finite_in_unit_range(*actual));
                        assert_eq!(actual[3].to_bits(), expected[3].to_bits());
                        assert_eq!(bits(*actual), bits(*expected));
                    }
                    for (actual, expected) in colored_out.iter().zip(&colored) {
                        assert!(all_finite_in_unit_range(*actual));
                        assert_eq!(actual[3].to_bits(), expected[3].to_bits());
                        if strength == 0.0 || blend == 100.0 {
                            assert_eq!(bits(*actual), bits(*expected));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn k12_flat_colour_neutralizes_when_supported_and_extreme_bins_fall_back() {
        let flat_colour = vec![[bin_center(64), bin_center(115), bin_center(204), 0.5]; 8];
        let active = grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let (out, changed) = apply(&flat_colour, &active);
        assert!(changed);
        assert!(all_finite_in_unit_range(out[0]));
        let minimum = out[0][..3].iter().copied().fold(f32::INFINITY, f32::min);
        let maximum = out[0][..3].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(maximum - minimum <= 1.0e-4);
        assert!(minimum > 0.0 && maximum < 1.0);
        assert_ne!(bits(out[0]), bits(flat_colour[0]));
        assert_eq!(out[0][3].to_bits(), 0.5_f32.to_bits());

        let black_and_white = vec![[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]];
        let (fallback, changed) = apply(&black_and_white, &active);
        assert!(!changed);
        for (actual, expected) in fallback.iter().zip(&black_and_white) {
            assert_eq!(bits(*actual), bits(*expected));
        }
    }

    #[test]
    fn k13_zero_neutral_strength_is_exactly_the_base_stretch() {
        let frame = vec![
            [level(0.2), level(0.2), level(0.2), 1.0],
            [bin_center(128), bin_center(128), bin_center(128), 0.5],
            [level(0.8), level(0.8), level(0.8), 0.25],
        ];
        let lower = level(0.2);
        let upper = level(0.8);
        let (zero_strength, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        for (pixel, original) in zero_strength.iter().zip(&frame) {
            let expected = ((original[0] - lower) / (upper - lower)).clamp(0.0, 1.0);
            assert_eq!(pixel[0], expected);
            let actual = bits(*pixel);
            assert_eq!(actual[0], expected.to_bits());
            assert_eq!(actual[1], expected.to_bits());
            assert_eq!(actual[2], expected.to_bits());
            assert_eq!(pixel[3].to_bits(), original[3].to_bits());
        }
        let (no_neutral, _) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.5, 0.0]));
        for (pixel, expected) in no_neutral.iter().zip(&zero_strength) {
            assert!(pixel[..3].iter().all(|value| value.is_finite()));
            assert_eq!(bits(*pixel), bits(*expected));
        }
    }

    #[test]
    fn k14_equal_channel_samples_keep_equal_outputs_after_neutralization() {
        let frame: Vec<[f32; 4]> = [13, 64, 128, 191, 242]
            .iter()
            .map(|bin| {
                let value = bin_center(*bin);
                [value, value, value, 0.5]
            })
            .collect();
        for strength in [0.25_f32, 0.5, 1.0] {
            let (out, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, strength, 0.0]));
            assert!(changed);
            for (pixel, original) in out.iter().zip(&frame) {
                assert_eq!(bits(*pixel)[0], bits(*pixel)[1]);
                assert_eq!(bits(*pixel)[1], bits(*pixel)[2]);
                assert_eq!(pixel[3].to_bits(), original[3].to_bits());
            }
        }
    }

    #[test]
    fn k15_unequal_anchors_move_toward_equality_and_gamma_ratio_is_clamped() {
        let flat_colour = vec![[bin_center(64), bin_center(115), bin_center(204), 1.0]; 8];
        let (base, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(!changed);
        for (pixel, original) in base.iter().zip(&flat_colour) {
            assert_eq!(bits(*pixel), bits(*original));
        }

        let (full, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        assert!(changed);
        let minimum = full[0][..3].iter().copied().fold(f32::INFINITY, f32::min);
        let maximum = full[0][..3].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(maximum - minimum <= 1.0e-4);
        assert!(minimum > 0.0 && maximum < 1.0);
        assert_eq!(full[0][3].to_bits(), 1.0_f32.to_bits());
        for pixel in &full[1..] {
            assert_eq!(bits(*pixel), bits(full[0]));
        }

        let (half, changed) = apply(&flat_colour, &grade([0.0, 0.0, 0.0, 0.0, 0.5, 0.0]));
        assert!(changed);
        for channel in 0..3 {
            let before = flat_colour[0][channel];
            let after = full[0][channel];
            let middle = half[0][channel];
            let low = before.min(after);
            let high = before.max(after);
            assert!(middle >= low - 1.0e-6 && middle <= high + 1.0e-6);
        }
        assert_ne!(bits(half[0]), bits(base[0]));
        assert_ne!(bits(half[0]), bits(full[0]));

        let extreme_flat = vec![[bin_center(1), bin_center(230), bin_center(230), 1.0]; 8];
        let (out, changed) = apply(&extreme_flat, &grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]));
        assert!(changed);
        for pixel in &out {
            assert!(all_finite_in_unit_range(*pixel));
        }
        assert!(out[0][0] > extreme_flat[0][0]);
        assert!(out[0][1] < extreme_flat[0][1]);
        assert_eq!(out[0][1].to_bits(), out[0][2].to_bits());
        assert_eq!(out[0][3].to_bits(), 1.0_f32.to_bits());
        assert_eq!(clamp_gamma_raw(0.1), 0.25);
        assert_eq!(clamp_gamma_raw(10.0), 4.0);
        assert_eq!(clamp_gamma_raw(1.0), 1.0);
    }

    #[test]
    fn k16_rgb_transition_is_independent_of_alpha_and_alpha_is_preserved() {
        let frame = vec![
            [0.2, 0.4, 0.8, 1.0],
            [0.4, 0.2, 0.8, f32::MIN_POSITIVE],
            [0.8, 0.8, 0.2, 0.5],
        ];
        let active = grade([0.0, 0.0, 0.0, 0.0, 0.75, 0.0]);
        let (out, changed) = apply(&frame, &active);
        assert!(changed);
        let mut alpha_group = frame.clone();
        for pixel in &mut alpha_group {
            pixel[3] = 1.0;
        }
        let (group_out, changed) = apply(&alpha_group, &active);
        assert!(changed);
        for index in 0..frame.len() {
            assert_eq!(bits(out[index])[..3], bits(group_out[index])[..3]);
            assert_eq!(out[index][3].to_bits(), frame[index][3].to_bits());
        }
    }

    #[test]
    fn k17_ineligible_pixels_never_affect_statistics_or_output() {
        let eligible = [
            [0.2, 0.3, 0.45, 1.0],
            [0.4, 0.5, 0.6, 0.8],
            [0.65, 0.7, 0.75, 0.5],
            [0.85, 0.9, 0.95, 0.25],
        ];
        let ineligible_one = [
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, -1.0],
            [f32::NAN, 0.5, 0.5, 1.0],
            [0.5, f32::INFINITY, 0.5, 0.3],
            [0.5, 0.5, f32::NEG_INFINITY, 0.3],
            [0.5, 0.5, 0.5, f32::NAN],
            [0.5, 0.5, 0.5, f32::INFINITY],
        ];
        let ineligible_two = [
            [0.9, 0.1, 0.3, 0.0],
            [0.2, 0.2, 0.2, -2.0],
            [f32::INFINITY, 0.9, 0.1, 1.0],
            [0.8, f32::NEG_INFINITY, 0.2, 0.3],
            [0.2, 0.9, f32::INFINITY, 0.3],
            [0.7, 0.2, 0.7, f32::NEG_INFINITY],
            [0.6, 0.3, 0.3, f32::NAN],
        ];
        let mut frame_one = eligible.to_vec();
        frame_one.extend_from_slice(&ineligible_one);
        let mut frame_two = eligible.to_vec();
        frame_two.extend_from_slice(&ineligible_two);
        let active = grade([0.0, 0.0, 10.0, 10.0, 1.0, 0.0]);
        let (out_one, _) = apply(&frame_one, &active);
        let (out_two, _) = apply(&frame_two, &active);
        for index in 0..eligible.len() {
            assert_eq!(bits(out_one[index]), bits(out_two[index]));
        }
        for index in 0..ineligible_one.len() {
            assert_eq!(
                bits(out_one[eligible.len() + index]),
                bits(ineligible_one[index])
            );
            assert_eq!(
                bits(out_two[eligible.len() + index]),
                bits(ineligible_two[index])
            );
        }
    }

    #[test]
    fn k18_base_terminal_values_clamp_and_blend_before_texture_clamp() {
        let frame = vec![[-0.5, 0.5, 1.5, 1.0], [1.2, -0.2, 0.4, 0.5]];
        let (full, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(changed);
        assert_eq!(full[0][0].to_bits(), 0.0_f32.to_bits());
        assert!(full[0][1] > 0.0 && full[0][1] < 1.0);
        assert_eq!(full[0][2].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[0][3].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[1][0].to_bits(), 1.0_f32.to_bits());
        assert_eq!(full[1][1].to_bits(), 0.0_f32.to_bits());
        assert_eq!(full[1][2].to_bits(), 0.0_f32.to_bits());
        assert_eq!(full[1][3].to_bits(), 0.5_f32.to_bits());

        let (blended, changed) = apply(&frame, &grade([0.0, 0.0, 0.0, 0.0, 0.0, 50.0]));
        assert!(changed);
        for index in 0..frame.len() {
            for channel in 0..3 {
                let expected = 0.5_f32 * full[index][channel] + 0.5_f32 * frame[index][channel];
                assert_eq!(blended[index][channel].to_bits(), expected.to_bits());
            }
        }
        assert_eq!(blended[0][0].to_bits(), (-0.25_f32).to_bits());
        assert_eq!(blended[0][2].to_bits(), 1.25_f32.to_bits());
        assert!(all_finite_in_unit_range(full[0]));
        assert!(all_finite_in_unit_range(full[1]));
    }

    #[test]
    fn k19_full_blend_is_identity_and_partial_blend_uses_original_per_channel() {
        let frame = vec![
            [0.05, 0.3, 0.6, 1.0],
            [0.2, 0.4, 0.7, 0.75],
            [0.5, 0.5, 0.5, 1.0],
            [0.7, 0.8, 0.9, 1.0],
            [0.98, 0.99, 0.95, 1.0],
            [0.4, 0.4, 1.4, 1.0],
            [0.4, 0.4, 0.4, 0.0],
            [f32::NAN, 0.4, 0.4, 1.0],
        ];
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.4, 0.0]);
        let (full, changed) = apply(&frame, &active);
        assert!(changed);
        for index in 0..frame.len() {
            if is_eligible(&frame[index]) {
                assert!(all_finite_in_unit_range(full[index]));
            } else {
                assert_eq!(bits(full[index]), bits(frame[index]));
            }
            assert_eq!(full[index][3].to_bits(), frame[index][3].to_bits());
        }

        let identity_grade = grade([0.0, 0.0, 10.0, 10.0, 0.4, 100.0]);
        let mut identity_out = frame.clone();
        assert_eq!(
            auto_correct_frame_f32(&mut identity_out, &identity_grade),
            Ok(false)
        );
        for (actual, original) in identity_out.iter().zip(&frame) {
            assert_eq!(bits(*actual), bits(*original));
        }

        let blend = 0.4_f32;
        let inverse = 1.0_f32 - blend;
        let (partial, _) = apply(&frame, &grade([0.0, 0.0, 10.0, 10.0, 0.4, 40.0]));
        for index in 0..frame.len() {
            let eligible = is_eligible(&frame[index]);
            for channel in 0..3 {
                let expected = if eligible {
                    inverse * full[index][channel] + blend * frame[index][channel]
                } else {
                    frame[index][channel]
                };
                assert_eq!(partial[index][channel].to_bits(), expected.to_bits());
            }
            assert_eq!(partial[index][3].to_bits(), frame[index][3].to_bits());
        }
    }

    #[test]
    fn k20_processing_is_deterministic_and_pixel_order_independent() {
        let frame: Vec<[f32; 4]> = (0..12)
            .map(|index| {
                let red = (0.05_f32 + index as f32 * 0.071).min(0.95);
                let green = (0.08_f32 + ((index * 5) % 12) as f32 * 0.07).min(0.95);
                let blue = 0.1_f32 + ((index * 7) % 12) as f32 * 0.06;
                [red, green, blue, 0.25_f32 + ((index * 3) % 8) as f32 * 0.09]
            })
            .collect();
        let active = grade([0.0, 0.0, 10.0, 10.0, 0.7, 0.0]);
        let (first, changed) = apply(&frame, &active);
        assert!(changed);
        let mut twice = frame.clone();
        assert_eq!(auto_correct_frame_f32(&mut twice, &active), Ok(true));
        assert_eq!(bits_of_slice(&twice), bits_of_slice(&first));

        let mut permuted = vec![[0.0_f32; 4]; frame.len()];
        let mut mapping = Vec::with_capacity(frame.len());
        for old in 0..frame.len() {
            let new = (old * 5 + 2) % frame.len();
            permuted[new] = frame[old];
            mapping.push((old, new));
        }
        let (permuted_out, _) = apply(&permuted, &active);
        for (old, new) in mapping {
            assert_eq!(bits(permuted_out[new]), bits(first[old]));
        }
    }

    fn bits_of_slice(pixels: &[[f32; 4]]) -> Vec<[u32; 4]> {
        pixels.iter().map(|pixel| bits(*pixel)).collect()
    }

    #[test]
    fn k21_quantile_bins_use_whole_bins_and_survive_ties_and_rounding() {
        let mut hist = [0_u64; 256];
        hist[20] = 9;
        hist[30] = 2;
        hist[200] = 89;
        assert_eq!(lower_trim_bin(&hist, 100, 10.0), 30);
        assert_eq!(upper_trim_bin(&hist, 100, 10.0), 200);

        hist = [0; 256];
        hist[20] = 2;
        hist[150] = 2;
        hist[200] = 9;
        assert_eq!(upper_trim_bin(&hist, 13, 10.0), 200);
        assert_eq!(lower_trim_bin(&hist, 13, 10.0), 20);

        hist = [0; 256];
        hist[40] = 6;
        hist[100] = 4;
        assert_eq!(lower_trim_bin(&hist, 10, 50.0), 40);
        hist = [0; 256];
        hist[100] = 4;
        hist[200] = 6;
        assert_eq!(upper_trim_bin(&hist, 10, 50.0), 200);
        assert_eq!(lower_trim_bin(&hist, 10, 50.0), 200);

        hist = [0; 256];
        let occupied = [13, 77];
        for bin in occupied {
            hist[bin] = 4;
        }
        assert_eq!(lower_trim_bin(&hist, 8, 0.0), 13);
        assert_eq!(upper_trim_bin(&hist, 8, 0.0), 77);
        hist = [0; 256];
        hist[5] = 2;
        hist[50] = 8;
        assert_eq!(lower_trim_bin(&hist, 10, 10.0), 5);

        hist = [0; 256];
        hist[30] = 1;
        hist[31] = 99;
        assert_eq!(lower_trim_bin(&hist, 100, 0.1_f32), 30);
        hist = [0; 256];
        hist[19] = 1;
        hist[20] = 1;
        hist[21] = 998;
        assert_eq!(lower_trim_bin(&hist, 1000, 0.1_f32), 20);
        hist = [0; 256];
        hist[10] = 2;
        hist[150] = 1;
        hist[151] = 1;
        hist[200] = 8;
        assert_eq!(upper_trim_bin(&hist, 12, 0.1_f32), 200);
    }

    #[test]
    fn k22_supported_paths_stay_finite_in_unit_range_even_for_extremes() {
        let frame = vec![
            [0.1, 0.2, 0.3, 1.0],
            [0.5, 0.45, 0.55, 0.75],
            [0.9, 0.85, 0.95, 0.5],
            [0.8, 0.9, 0.2, 0.25],
            [f32::MAX, f32::MIN, f32::MIN_POSITIVE, 1.0],
            [-1.0e38, 1.0e38, 0.5, 0.5],
            [0.0, 1.0, -0.0, 1.0],
            [f32::MAX, f32::MAX, f32::MAX, f32::MAX],
        ];
        let grades = [
            grade([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            grade([0.0, 0.0, 10.0, 10.0, 1.0, 0.0]),
            grade([0.0, 0.0, 10.0, 10.0, 1.0, 50.0]),
            grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
        ];
        for active in grades {
            let (out, _) = apply(&frame, &active);
            for (pixel, original) in out.iter().zip(&frame) {
                assert!(pixel[..3].iter().all(|value| value.is_finite()));
                if active.blend_with_original() != 50.0 {
                    assert!(all_finite_in_unit_range(*pixel));
                }
                assert_eq!(pixel[3].to_bits(), original[3].to_bits());
            }
        }
    }

    #[test]
    fn k23_unsupported_restrictions_fail_closed_and_checkpoints_cancel_cleanly() {
        let frame = vec![[0.2, 0.4, 0.8, 1.0]; 8];
        let mut unchanged = frame.clone();
        let smoothing_only = grade([0.01, 0.0, 0.0, 0.0, 0.0, 100.0]);
        let error = auto_correct_frame_f32(&mut unchanged, &smoothing_only)
            .expect_err("temporal smoothing is unsupported");
        assert_eq!(error, AutoCorrectError::TemporalSmoothingUnsupported);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));

        let scene_only = grade([0.0, 0.1, 0.0, 0.0, 0.0, 100.0]);
        let error = auto_correct_frame_f32(&mut unchanged, &scene_only)
            .expect_err("scene detection is unsupported");
        assert_eq!(error, AutoCorrectError::SceneDetectionUnsupported);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));

        let both = grade([0.01, 0.1, 0.0, 0.0, 0.0, 100.0]);
        let error =
            auto_correct_frame_f32(&mut unchanged, &both).expect_err("both unsupported fields");
        assert_eq!(error, AutoCorrectError::TemporalSmoothingUnsupported);
        assert_eq!(bits_of_slice(&unchanged), bits_of_slice(&frame));

        let active = grade([0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let large = vec![[0.2, 0.4, 0.8, 1.0]; CHECKPOINT_STRIDE + 1];

        let mut first_attempt = large.clone();
        let mut calls = 0_usize;
        let error = apply_auto_correct_f32_controlled(&mut first_attempt, &active, &mut || {
            calls += 1;
            if calls == 1 {
                Err(2_usize)
            } else {
                Ok(())
            }
        })
        .expect_err("first checkpoint must cancel");
        assert!(matches!(error, AutoCorrectControlledError::Checkpoint(2)));
        assert_eq!(calls, 1);
        assert_eq!(bits_of_slice(&first_attempt), bits_of_slice(&large));

        let mut third_attempt = large.clone();
        let mut calls = 0_usize;
        let error = apply_auto_correct_f32_controlled(&mut third_attempt, &active, &mut || {
            calls += 1;
            if calls == 3 {
                Err(3_usize)
            } else {
                Ok(())
            }
        })
        .expect_err("pass two first checkpoint must cancel");
        assert!(matches!(error, AutoCorrectControlledError::Checkpoint(3)));
        assert_eq!(calls, 3);
        assert_eq!(bits_of_slice(&third_attempt), bits_of_slice(&large));

        let mut success = large.clone();
        let mut calls = 0_usize;
        let changed = apply_auto_correct_f32_controlled(&mut success, &active, &mut || {
            calls += 1;
            Ok::<(), usize>(())
        })
        .expect("supported frame succeeds");
        assert!(changed);
        assert_eq!(calls, 4);
        for pixel in &success {
            assert!(all_finite_in_unit_range(*pixel));
            assert_eq!(pixel[3].to_bits(), 1.0_f32.to_bits());
        }
    }

    fn auto_correct_compile(
        effect: &crate::EffectNode,
    ) -> std::sync::Arc<crate::CompiledEffectGraph> {
        crate::compile_clip_effect_graph(
            std::slice::from_ref(effect),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect("compile supported auto correct graph")
    }

    fn set_auto_correct(
        effect: &mut crate::EffectNode,
        effect_type: &crate::EffectType,
        name: &str,
        value: f32,
    ) {
        effect
            .set_static_value_by_parameter(
                &effect_type.parameter_id(name).expect("auto correct parameter id"),
                mondrian_core::PropertyValue::Float(value),
            )
            .unwrap_or_else(|error| panic!("{name}={value} must be accepted: {error:?}"));
    }

    fn auto_correct_grade(compiled: &crate::CompiledEffectGraph) -> AutoCorrectGrade {
        let mut ops = compiled.graph().nodes.iter().filter_map(|node| match &node.kind {
            crate::EffectGraphNodeKind::UnaryEffect { op, .. }
                if matches!(op, crate::EffectRenderOp::AutoCorrect { .. }) =>
            {
                match op {
                    crate::EffectRenderOp::AutoCorrect { grade } => Some(*grade),
                    _ => None,
                }
            }
            _ => None,
        });
        let op = ops.next().expect("one auto correct unary op");
        assert!(ops.next().is_none(), "exactly one auto correct unary op");
        op
    }

    #[test]
    fn m01_property_catalog_pins_six_float_controls_metadata_units_and_steps() {
        use crate::EffectType;
        use mondrian_core::PropertyValue;

        let effect_type = EffectType::AutoCorrect;
        let definition = crate::effect_definition(&effect_type).expect("auto correct definition");
        let properties = definition.default_properties();
        assert_eq!(properties.iter().count(), 6);
        let expected = [
            (
                "temporal_smoothing",
                "瞬时平滑（秒）",
                0.0_f32,
                10.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::TimelineTime,
            ),
            (
                "scene_detection",
                "场景检测",
                0.0_f32,
                1.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Unitless,
            ),
            (
                "trim_black",
                "修剪黑色",
                0.0_f32,
                10.0_f32,
                0.1_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
            (
                "trim_white",
                "修剪白色",
                0.0_f32,
                10.0_f32,
                0.1_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
            (
                "neutral_midtones",
                "对齐中性中间调",
                0.0_f32,
                1.0_f32,
                0.0_f32,
                0.01_f64,
                mondrian_core::automation::ParameterUnit::Normalized,
            ),
            (
                "blend_with_original",
                "与原始图像混合",
                0.0_f32,
                100.0_f32,
                0.0_f32,
                0.1_f64,
                mondrian_core::automation::ParameterUnit::Percent,
            ),
        ];
        for (index, (name, label, minimum, maximum, default, step, unit)) in
            expected.into_iter().enumerate()
        {
            let path = effect_type.property_path(name);
            let property = properties.property(&path).unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(property.descriptor.path, path);
            assert_eq!(property.descriptor.display_name, label);
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("自动校正")
            );
            assert_eq!(
                property.descriptor.ui_metadata.display_order,
                Some(index as u32),
                "catalog order must match the six-parameter order"
            );
            assert!(!property.descriptor.ui_metadata.supports_spatial);
            assert_eq!(
                property.descriptor.schema.value_type,
                mondrian_core::automation::PropertyValueType::Float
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
            assert!(
                property.descriptor.schema.enum_options.is_empty(),
                "{name} is numeric, not an enum"
            );
            let numeric =
                property.descriptor.schema.numeric.as_ref().expect("bounded numeric property");
            assert_eq!(numeric.len(), 1, "{name} has exactly one numeric channel");
            let contract = numeric.first().expect("one numeric contract");
            assert_eq!(contract.hard_range.min, f64::from(minimum));
            assert_eq!(contract.hard_range.max, f64::from(maximum));
            assert_eq!(contract.step, Some(step));
        }
        assert!(properties.property(&effect_type.property_path("mode")).is_none());
    }

    #[test]
    fn m02_compiler_appends_for_supported_grades_preserves_its_grade_and_omits_only_for_blend_100()
    {
        use crate::EffectGraphBuildError;
        use crate::EffectType;

        let effect_type = EffectType::AutoCorrect;
        let mut effect = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        let default = auto_correct_compile(&effect);
        assert!(!default.graph().is_identity());
        assert_eq!(auto_correct_grade(&default), AutoCorrectGrade::default());

        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.0);
        set_auto_correct(&mut effect, &effect_type, "scene_detection", 0.0);
        set_auto_correct(&mut effect, &effect_type, "trim_black", 0.3);
        set_auto_correct(&mut effect, &effect_type, "trim_white", 0.25);
        set_auto_correct(&mut effect, &effect_type, "neutral_midtones", 0.2);
        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 35.0);
        let supported = auto_correct_compile(&effect);
        let expected = grade([0.0, 0.0, 0.3, 0.25, 0.2, 35.0]);
        assert_eq!(auto_correct_grade(&supported), expected);

        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 100.0);
        let identity = auto_correct_compile(&effect);
        assert!(
            identity.graph().is_identity(),
            "blend 100 must omit the op and any node"
        );
        assert!(identity.graph().nodes.iter().all(|node| !matches!(
            &node.kind,
            crate::EffectGraphNodeKind::UnaryEffect {
                op: crate::EffectRenderOp::AutoCorrect { .. },
                ..
            }
        )));

        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.25);
        let error = crate::compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect_err("temporal smoothing must be rejected even when blend is 100");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                if reason == "auto correct temporal smoothing is not supported; set 瞬时平滑（秒） to 0"
        ));
        set_auto_correct(&mut effect, &effect_type, "temporal_smoothing", 0.0);
        set_auto_correct(&mut effect, &effect_type, "scene_detection", 0.5);
        let error = crate::compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::WorkingColorSpace::LinearRec709,
        )
        .expect_err("scene detection must be rejected even when blend is 100");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                if reason == "auto correct scene detection is not supported; set 场景检测 to 0"
        ));
    }

    #[test]
    fn m03_compiler_and_authoring_reject_unsupported_and_out_of_domain_values_fail_closed() {
        use crate::EffectGraphBuildError;
        use crate::EffectType;
        use mondrian_core::PropertyValue;

        let effect_type = EffectType::AutoCorrect;
        let compile_effect = |effect: &crate::EffectNode| {
            crate::compile_clip_effect_graph(
                std::slice::from_ref(effect),
                &[],
                mondrian_core::TimelineTime::ZERO,
                mondrian_core::WorkingColorSpace::LinearRec709,
            )
        };

        for (name, value, unsupported) in [
            (
                "temporal_smoothing",
                0.01,
                "auto correct temporal smoothing is not supported; set 瞬时平滑（秒） to 0",
            ),
            (
                "scene_detection",
                0.01,
                "auto correct scene detection is not supported; set 场景检测 to 0",
            ),
        ] {
            let mut effect =
                crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
            set_auto_correct(&mut effect, &effect_type, name, value);
            let error = compile_effect(&effect).expect_err("nonzero unsupported control must fail");
            assert!(matches!(
                error,
                EffectGraphBuildError::InvalidAuthorState { ref reason, .. } if reason == unsupported
            ));
        }

        for (name, value) in [
            ("temporal_smoothing", -0.01),
            ("scene_detection", 1.01),
            ("trim_black", 10.01),
            ("trim_white", -0.01),
            ("neutral_midtones", 1.01),
            ("blend_with_original", 100.01),
        ] {
            let mut effect =
                crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
            let rejected = effect
                .set_static_value_by_parameter(
                    &effect_type.parameter_id(name).expect("parameter id"),
                    PropertyValue::Float(value),
                )
                .expect_err("out-of-domain authoring must be rejected");
            assert!(format!("{rejected:?}").contains(name));
        }
        let mut non_finite =
            crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        assert!(
            non_finite
                .set_static_value_by_parameter(
                    &effect_type.parameter_id("trim_black").expect("parameter id"),
                    PropertyValue::Float(f32::NAN),
                )
                .is_err(),
            "non-finite authoring must be rejected"
        );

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

        let clean = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        for (name, value) in [
            ("temporal_smoothing", -1.0_f32),
            ("scene_detection", 2.0),
            ("trim_black", 11.0),
            ("trim_white", -1.0),
            ("neutral_midtones", 1.5),
            ("blend_with_original", 101.0),
        ] {
            let mut document = serde_json::to_value(&clean).expect("serialize");
            overwrite_static_value(
                &mut document,
                &format!("auto_correct.{name}"),
                serde_json::json!({"Float": value}),
            );
            let tampered: crate::EffectNode =
                serde_json::from_value(document).expect("reopen tampered node");
            let error =
                compile_effect(&tampered).expect_err("tampered out-of-domain value must fail");
            let matched = matches!(
                &error,
                EffectGraphBuildError::InvalidAuthorState { reason, .. }
                    if reason.contains(name) && reason.contains("outside")
            );
            assert!(
                matched,
                "{name} must be rejected by the compiler with a named range reason: {error:?}"
            );
        }
    }

    #[test]
    fn m04_definition_and_compiled_graph_are_cpu_float32_full_frame_current_frame_zero_scratch() {
        use crate::EffectType;
        use crate::{
            EffectDeterminism, EffectExecutionModes, EffectGraphNodeKind, EffectGraphTopology,
            EffectProcessingBackend, EffectResourceLifetime, EffectRoiPropagation,
            EffectStateModel, EffectTemporalInputExtent, EffectWorkingPrecision,
        };

        let effect_type = EffectType::AutoCorrect;
        let definition = crate::effect_definition(&effect_type).expect("definition");
        let contract = definition.execution_contract();
        assert_eq!(contract.execution_modes, EffectExecutionModes::CPU_F32);
        assert_eq!(contract.determinism, EffectDeterminism::Deterministic);
        assert_eq!(contract.state_model, EffectStateModel::Stateless);
        assert_eq!(
            contract.temporal_input,
            EffectTemporalInputExtent::CURRENT_FRAME
        );
        assert_eq!(contract.roi_propagation, EffectRoiPropagation::FullFrame);
        assert_eq!(contract.resource_lifetime, EffectResourceLifetime::Frame);
        assert_eq!(contract.topology, EffectGraphTopology::LinearChain);
        assert!(!contract.execution_modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));

        let effect = crate::instantiate_effect_node(effect_type).expect("instantiate");
        let compiled = auto_correct_compile(&effect);
        assert!(!compiled.graph().is_identity());
        let envelope = compiled.execution_envelope();
        assert_eq!(envelope.stages().len(), 1);
        assert_eq!(
            envelope.aggregate().execution_modes,
            EffectExecutionModes::CPU_F32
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
                    Some(EffectExecutionModes::CPU_F32)
                );
                assert!(matches!(node.kind, EffectGraphNodeKind::UnaryEffect { .. }));
            }
        }
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
        let op = crate::EffectRenderOp::AutoCorrect { grade: auto_correct_grade(&compiled) };
        assert_eq!(crate::adjustment::render_op_f32_scratch_frames(&op), 0);
        assert!(crate::spatial_pass_for(&op).is_none());
    }

    #[test]
    fn m05_hash_shape_and_equality_are_deterministic_and_every_field_changes_identity() {
        fn op(grade: AutoCorrectGrade) -> crate::EffectRenderOp {
            crate::EffectRenderOp::AutoCorrect { grade }
        }
        fn op_hash(op: &crate::EffectRenderOp) -> u64 {
            let mut state = DefaultHasher::new();
            op.hash_signature(&mut state);
            state.finish()
        }

        let base = grade([0.0, 0.0, 0.1, 0.1, 0.0, 25.0]);
        assert_eq!(base, grade([0.0, 0.0, 0.1, 0.1, 0.0, 25.0]));
        let base_op = op(base);
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&base_op),
            178
        );
        let mut expected = DefaultHasher::new();
        178_u8.hash(&mut expected);
        base.hash(&mut expected);
        assert_eq!(op_hash(&base_op), expected.finish());
        assert_eq!(crate::EffectType::AutoCorrect.key(), "builtin.auto_correct");
        assert_eq!(crate::EffectType::AutoCorrect.display_name(), "自动校正");

        let replacements = [1.0, 1.0, 2.0, 2.0, 0.5, 100.0];
        let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 25.0];
        for (index, replacement) in replacements.into_iter().enumerate() {
            values[index] = replacement;
            let changed = grade(values);
            values = [0.0, 0.0, 0.1, 0.1, 0.0, 25.0];
            assert_ne!(base, changed, "field {index} must affect grade equality");
            assert_ne!(
                hash_of(base),
                hash_of(changed),
                "field {index} must affect grade hash"
            );
            let changed_op = op(changed);
            assert!(
                matches!(changed_op, crate::EffectRenderOp::AutoCorrect { grade } if grade == changed),
                "field {index} must change the carried render-op grade"
            );
            assert_ne!(
                op_hash(&base_op),
                op_hash(&changed_op),
                "field {index} must affect op hash"
            );
            assert_eq!(
                crate::heterogeneous_execution::effect_operation_shape_tag(&changed_op),
                178,
                "all field combinations share the AutoCorrect shape tag"
            );
        }
    }

    #[test]
    fn i01_full_frame_adjustment_dispatch_equals_public_kernel_bits_and_reports_supported() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let active = grade([0.0, 0.0, 0.2, 0.15, 0.2, 35.0]);
        let original = vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [2.0, -0.3, 0.9, 0.2],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
        ];
        let mut expected = original.clone();
        let expected_changed =
            auto_correct_frame_f32(&mut expected, &active).expect("supported public kernel");
        let mut actual = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut actual,
            crate::adjustment::EffectRasterRegion::full_frame(4, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: active },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("full-frame adjustment dispatch");
        assert!(changed);
        assert!(expected_changed);
        assert_eq!(bits_of_slice(&actual), bits_of_slice(&expected));
    }

    #[test]
    fn i02_proper_subregion_is_unsupported_without_partial_histogram_or_publishable_change() {
        use mondrian_core::ImageSampling;
        use std::convert::Infallible;

        let original = vec![[0.2, 0.4, 0.8, 1.0]; 4];
        let mut region = original.clone();
        let changed = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut region,
            crate::adjustment::EffectRasterRegion::new(4, 4, 0, 0, 2, 2),
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: AutoCorrectGrade::default() },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("proper subregion dispatch must not fail");
        assert!(!changed, "a global histogram must require the whole raster");
        assert_eq!(bits_of_slice(&region), bits_of_slice(&original));
    }

    #[test]
    fn i03_compiled_cpu_float32_execution_is_full_frame_and_invalid_temporal_fails_closed() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
            EffectFrameExtent, EffectType, EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{
            ColorFrameAlpha, ImageSampling, PropertyValue, TimelineTime, WorkingColorSpace,
        };
        use std::convert::Infallible;

        let effect_type = EffectType::AutoCorrect;
        let mut effect = crate::instantiate_effect_node(effect_type.clone()).expect("instantiate");
        set_auto_correct(&mut effect, &effect_type, "trim_black", 0.2);
        set_auto_correct(&mut effect, &effect_type, "trim_white", 0.15);
        set_auto_correct(&mut effect, &effect_type, "neutral_midtones", 0.2);
        set_auto_correct(&mut effect, &effect_type, "blend_with_original", 35.0);
        let compiled = crate::compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect("compile auto correct");
        let pixels = vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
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
            auto_correct_frame_f32(&mut expected, &grade([0.0, 0.0, 0.2, 0.15, 0.2, 35.0]))
                .expect("supported grade");
        assert!(expected_changed);
        assert_eq!(bits_of_slice(output.pixels()), bits_of_slice(&expected));

        let mut invalid = pixels.clone();
        let error = crate::adjustment::apply_render_op_f32_controlled(
            &mut invalid,
            4,
            2,
            ImageSampling::UNIT_SQUARE,
            &crate::EffectRenderOp::AutoCorrect { grade: grade([0.2, 0.0, 0.1, 0.1, 0.0, 0.0]) },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect_err("invalid temporal state must fail rather than return identity");
        assert!(matches!(
            error,
            crate::adjustment::ControlledRenderOpF32Error::AutoCorrect(
                AutoCorrectError::TemporalSmoothingUnsupported
            )
        ));
        assert_eq!(bits_of_slice(&invalid), bits_of_slice(&pixels));
        let _ = PropertyValue::Float(0.0);
    }

    #[test]
    fn i04_gpu_admission_rejects_auto_correct_with_existing_mode_not_admitted_and_no_aux_slot() {
        use crate::{
            lower_effect_graph_node_to_gpu_point_plan, lower_effect_graph_to_gpu_plan,
            EffectExecutionAdmissionError, EffectExecutionModes, EffectGpuPlanBlocker,
            EffectGraphNodeKind, EffectProcessingBackend, EffectRenderOp, EffectType,
            EffectWorkingPrecision,
        };

        let effect_type = EffectType::AutoCorrect;
        let effect = crate::instantiate_effect_node(effect_type).expect("instantiate");
        let compiled = auto_correct_compile(&effect);
        let error = lower_effect_graph_to_gpu_plan(&compiled)
            .expect_err("CPU-only AutoCorrect must not get a whole-graph GPU plan");
        assert!(matches!(
            error,
            EffectGpuPlanBlocker::ExecutionContract(
                EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                    backend: EffectProcessingBackend::Gpu,
                    precision: EffectWorkingPrecision::Float32,
                    admitted,
                    ..
                }
            ) if admitted == EffectExecutionModes::CPU_F32
        ));

        let node_id = compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::AutoCorrect { .. }, ..
                } => Some(node.id),
                _ => None,
            })
            .expect("auto correct node id");
        let node_error = lower_effect_graph_node_to_gpu_point_plan(&compiled, node_id)
            .expect_err("CPU-only node must not be assigned a GPU kernel");
        assert!(matches!(
            node_error,
            EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { node_id: rejected, admitted }
                if rejected == node_id && admitted == EffectExecutionModes::CPU_F32
        ));
        let tail_error = crate::lower_effect_graph_nodes_to_gpu_plan(&compiled, &[node_id])
            .expect_err("CPU-only tail must not be assigned a GPU kernel");
        assert!(matches!(
            tail_error,
            EffectGpuPlanBlocker::NodeExecutionModeNotAdmitted { node_id: rejected, admitted }
                if rejected == node_id && admitted == EffectExecutionModes::CPU_F32
        ));
        assert!(compiled.auxiliary_inputs().is_empty());
        assert!(!compiled.has_auxiliary_effects());
    }

    #[test]
    fn i05_shape_tag_counts_modes_and_spatial_route_never_admit_a_gpu_or_spatial_variant() {
        use crate::{
            EffectExecutionModes, EffectProcessingBackend, EffectType, EffectWorkingPrecision,
        };

        let op =
            crate::EffectRenderOp::AutoCorrect { grade: grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]) };
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&op),
            178
        );
        let mut expected = DefaultHasher::new();
        178_u8.hash(&mut expected);
        grade([0.0, 0.0, 0.1, 0.1, 0.0, 50.0]).hash(&mut expected);
        let mut actual = DefaultHasher::new();
        op.hash_signature(&mut actual);
        assert_eq!(actual.finish(), expected.finish());
        assert!(crate::spatial_pass_for(&op).is_none());
        let modes = crate::effect_definition(&EffectType::AutoCorrect)
            .expect("definition")
            .execution_contract()
            .execution_modes;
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
                let expected = backend == EffectProcessingBackend::Cpu
                    && precision == EffectWorkingPrecision::Float32;
                assert_eq!(
                    modes.contains(backend, precision),
                    expected,
                    "only CPU Float32 may be admitted; rejected ({backend:?}, {precision:?})"
                );
            }
        }
        assert_eq!(modes, EffectExecutionModes::CPU_F32);
        assert!(!modes.contains(
            EffectProcessingBackend::Gpu,
            EffectWorkingPrecision::Float32
        ));
        for field in 0..6 {
            let mut values = [0.0, 0.0, 0.1, 0.1, 0.0, 50.0];
            values[field] = match field {
                0 | 1 | 4 => 0.25,
                2 | 3 => 0.2,
                _ => 75.0,
            };
            let variant = crate::EffectRenderOp::AutoCorrect { grade: grade(values) };
            assert_eq!(
                crate::heterogeneous_execution::effect_operation_shape_tag(&variant),
                178
            );
            assert!(crate::spatial_pass_for(&variant).is_none());
        }
    }

    #[test]
    fn i06_builtin_registration_taxonomy_and_localized_presentations_include_auto_correct() {
        use std::collections::BTreeSet;

        use crate::EffectType;

        let effect_type = EffectType::AutoCorrect;
        assert_eq!(effect_type.key(), "builtin.auto_correct");
        assert_eq!(EffectType::from_key("builtin.auto_correct"), effect_type);
        assert_eq!(effect_type.display_name(), "自动校正");
        assert_eq!(effect_type.category_path(), vec!["颜色", "调色"]);
        assert_eq!(effect_type.property_namespace(), "auto_correct");
        assert_eq!(
            effect_type.property_path("trim_black"),
            "effect.auto_correct.trim_black"
        );
        let definition = crate::effect_definition(&effect_type).expect("auto correct definition");
        assert_eq!(definition.key(), "builtin.auto_correct");
        assert_eq!(definition.display_name(), "自动校正");
        assert_eq!(definition.category_path(), ["颜色", "调色"]);

        let effect =
            crate::instantiate_effect_node(effect_type.clone()).expect("auto correct node");
        effect
            .validate_author_state()
            .expect("default Auto Correct author state validates");
        for parameter in [
            "temporal_smoothing",
            "scene_detection",
            "trim_black",
            "trim_white",
            "neutral_midtones",
            "blend_with_original",
        ] {
            let parameter_id =
                effect_type.parameter_id(parameter).expect("stable Auto Correct parameter id");
            assert_eq!(
                parameter_id.as_str(),
                format!("mondrian.effect.builtin.auto_correct.{parameter}")
            );
        }
        for (_, property) in effect.properties.iter() {
            assert_eq!(
                property.descriptor.ui_metadata.group_name.as_deref(),
                Some("自动校正")
            );
        }

        let catalog = crate::effect_library_types();
        assert!(catalog.contains(&effect_type));
        let builtins = catalog
            .iter()
            .filter(|effect_type| !matches!(effect_type, EffectType::External(_)))
            .map(EffectType::key)
            .collect::<BTreeSet<_>>();
        assert_eq!(builtins.len(), 183);
        assert!(builtins.contains("builtin.auto_correct"));

        let tree = crate::effect_category_tree();
        let colors = tree.iter().find(|node| node.name == "颜色").expect("颜色 category root");
        let correction = colors
            .children
            .iter()
            .find(|node| node.name == "调色")
            .expect("颜色 / 调色 category");
        assert!(correction.effects.contains(&effect_type));
    }
}
