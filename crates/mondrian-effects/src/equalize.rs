//! Full-frame 8-bit-histogram tone equalization (`builtin.equalize`).
//!
//! One whole-frame histogram over covered straight pixels, followed by
//! continuous channel lookup tables. Both backends use fixed-size tables
//! and preserve uncovered samples without an additional raster.

use std::hash::{Hash, Hasher};

/// Lowest authored amount.
pub const EQUALIZE_MIN_AMOUNT: f32 = 0.0;
/// Highest authored amount.
pub const EQUALIZE_MAX_AMOUNT: f32 = 100.0;
/// Default authored amount: the full equalized result.
pub const EQUALIZE_DEFAULT_AMOUNT: f32 = 100.0;

/// Pixels between cancellation checkpoints while scanning the frame.
const CHECKPOINT_STRIDE: usize = 16_384;

/// The histogram and mapping flavour of an equalize grade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EqualizeMode {
    /// Independent red, green and blue histograms.
    Rgb,
    /// One perceptual-luminance histogram applied as a multiplicative gain.
    Brightness,
    /// One pooled histogram shared by the three colour channels.
    PhotoshopStyle,
}

impl EqualizeMode {
    /// Every mode, in menu order.
    pub const ALL: [Self; 3] = [Self::Rgb, Self::Brightness, Self::PhotoshopStyle];

    /// A single distribution for all three colour channels (stored choice 2).
    pub const POOLED_RGB: Self = Self::ALL[2];

    /// Stable authored key.
    #[must_use]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Rgb => "rgb",
            Self::Brightness => "brightness",
            Self::PhotoshopStyle => "photoshop_style",
        }
    }

    /// Resolves an authored key. Unknown keys are rejected, never defaulted.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_key() == key)
    }

    /// Generic inspector caption, independent of the persisted enum key.
    #[must_use]
    pub const fn label(self) -> &'static str {
        ["RGB", "亮度", "合并 RGB"][self as usize]
    }

    /// Localization key for the current presentation of a stored choice.
    pub const fn message_key(self) -> &'static str {
        ["rgb", "brightness", "pooled_rgb"][self as usize]
    }

    pub(crate) const fn legacy_label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Brightness => "亮度",
            Self::PhotoshopStyle => "Photoshop 样式",
        }
    }

    /// The default pools the three colour channels into one histogram.
    #[must_use]
    pub const fn default_mode() -> Self {
        Self::PhotoshopStyle
    }
}

impl Default for EqualizeMode {
    fn default() -> Self {
        Self::default_mode()
    }
}

/// Why an [`EqualizeGrade`] could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EqualizeError {
    /// The amount is not a finite percentage inside the authored range.
    #[error("equalize amount must be finite and within [0, 100]")]
    Amount,
}

/// Authorable parameters of one `builtin.equalize` node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqualizeGrade {
    mode: EqualizeMode,
    amount: f32,
}

impl EqualizeGrade {
    /// Builds a grade, rejecting values the authoring schema cannot express.
    pub fn new(mode: EqualizeMode, amount: f32) -> Result<Self, EqualizeError> {
        if !amount.is_finite() || !(EQUALIZE_MIN_AMOUNT..=EQUALIZE_MAX_AMOUNT).contains(&amount) {
            return Err(EqualizeError::Amount);
        }
        // Keep negative zero from producing a different content signature than
        // the exact identity amount.
        let amount = if amount == 0.0 { 0.0 } else { amount };
        Ok(Self { mode, amount })
    }

    /// The selected histogram mode.
    #[must_use]
    pub const fn mode(self) -> EqualizeMode {
        self.mode
    }

    /// The authored amount, in percent.
    #[must_use]
    pub const fn amount(self) -> f32 {
        self.amount
    }

    /// Whether this grade leaves every sample bit-exactly untouched.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.amount == 0.0
    }

    /// Mode ordinal, blend bits and the number of independent scans.
    pub fn gpu_controls(self) -> [u32; 4] {
        [
            self.mode as u32,
            (self.amount / 100.).to_bits(),
            if self.mode == EqualizeMode::Rgb { 3 } else { 1 },
            0,
        ]
    }

    /// Hashes the canonical grade identity used by the compiled graph.
    pub fn hash_signature<H: std::hash::Hasher>(&self, state: &mut H) {
        use std::hash::Hash;
        self.mode.hash(state);
        self.amount.to_bits().hash(state);
    }
}

impl Default for EqualizeGrade {
    fn default() -> Self {
        Self {
            mode: EqualizeMode::default(),
            amount: EQUALIZE_DEFAULT_AMOUNT,
        }
    }
}

impl Hash for EqualizeGrade {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mode.hash(state);
        self.amount.to_bits().hash(state);
    }
}

/// One scalar LUT over 8-bit quantized samples.
#[derive(Clone, Copy)]
struct EqualizeLut {
    values: [f32; 256],
    /// The histogram contained samples in only one bin, so equalization is the
    /// exact identity and must not quantize within-bin detail.
    identity: bool,
}

impl EqualizeLut {
    fn from_histogram(histogram: &[u64; 256], total: u64) -> Self {
        let mut values = [0.0_f32; 256];
        if total == 0 {
            return Self { values, identity: true };
        }
        let mut cdf = [0_u64; 256];
        let mut running = 0_u64;
        for (index, count) in histogram.iter().enumerate() {
            running += *count;
            cdf[index] = running;
        }
        let c_min = cdf.into_iter().find(|count| *count > 0).unwrap_or(0);
        if total <= c_min {
            return Self { values, identity: true };
        }
        let span = (total - c_min) as f32;
        for (index, count) in cdf.into_iter().enumerate() {
            values[index] = count.saturating_sub(c_min) as f32 / span;
        }
        Self { values, identity: false }
    }
}

/// The authored 8-bit level `round(clamp(value, 0, 1) * 255)`.
fn quantize(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Quantized Rec.709 luma level for one straight RGB sample. The result is in
/// 0..=255 and is the binning value for the brightness histogram.
fn brightness_level(pixel: &[f32; 4]) -> (u8, f32) {
    let red = quantize(pixel[0]) as f32;
    let green = quantize(pixel[1]) as f32;
    let blue = quantize(pixel[2]) as f32;
    let level = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
    (quantize(level / 255.0), (level / 255.0).clamp(0.0, 1.0))
}

fn mix_to_pixel(pixel: &mut [f32; 4], equalized: [f32; 3], blend: f32) {
    let mut mixed = [0.0_f32; 3];
    for (channel, value) in mixed.iter_mut().enumerate() {
        let source = pixel[channel];
        let target = equalized[channel];
        let value_out = if blend == 1.0 {
            target
        } else {
            source + (target - source) * blend
        };
        *value = value_out.clamp(0.0, 1.0);
    }
    pixel[0] = mixed[0];
    pixel[1] = mixed[1];
    pixel[2] = mixed[2];
}

// Merge one private table per chunk. No contention in the pixel loop and
// no dependency on worker completion order (only integer sums are merged).
fn equalize_with<const N: usize, E>(
    pixels: &mut [[f32; 4]],
    blend: f32,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
    vote: impl Fn(&mut [[u32; 256]; N], &[f32; 4]) + Sync,
    map: impl Fn(&[EqualizeLut; N], &[f32; 4]) -> [f32; 3] + Sync,
) -> Result<bool, E> {
    use std::convert::Infallible;
    let histograms = std::sync::Mutex::new([[0_u64; 256]; N]);
    crate::parallel::render_controlled::<CHECKPOINT_STRIDE, _, Infallible, _>(
        pixels,
        |_, chunk| {
            if chunk.is_empty() {
                return Ok(());
            }
            let mut local = [[0_u32; 256]; N];
            for pixel in chunk {
                if pixel[3] > 0. {
                    vote(&mut local, pixel);
                }
            }
            let mut output = histograms.lock().expect("histogram worker panicked");
            for (global, partial) in output.iter_mut().zip(&local) {
                for (count, &votes) in global.iter_mut().zip(partial) {
                    *count += u64::from(votes);
                }
            }
            Ok(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    let histograms = histograms.into_inner().expect("histogram worker panicked");
    let count = histograms[0].iter().sum();
    if count == 0 {
        return Ok(true);
    }
    let luts = histograms.map(|bins| EqualizeLut::from_histogram(&bins, count));
    crate::parallel::render_controlled::<CHECKPOINT_STRIDE, _, Infallible, _>(
        pixels,
        |_, chunk| {
            for pixel in chunk {
                if pixel[3] > 0. {
                    let tone = map(&luts, pixel);
                    mix_to_pixel(pixel, tone, blend);
                }
            }
            Ok(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}

fn lookup(lut: &EqualizeLut, value: f32) -> f32 {
    if lut.identity {
        value
    } else {
        lut.values[quantize(value) as usize]
    }
}

/// Applies equalization to a frame, yielding to `checkpoint` between chunks.
///
/// The caller must pass the complete raster: the histogram is global. The
/// returned flag is the "supported" flag expected by the unary dispatchers.
pub(crate) fn apply_equalize_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: &EqualizeGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if grade.is_identity() {
        checkpoint()?;
        return Ok(true);
    }

    let blend = grade.amount() / 100.;
    match grade.mode() {
        EqualizeMode::Rgb => equalize_with::<3, _>(
            pixels,
            blend,
            checkpoint,
            |bins, pixel| {
                for (channel, histogram) in bins.iter_mut().enumerate() {
                    histogram[quantize(pixel[channel]) as usize] += 1;
                }
            },
            |tables, pixel| std::array::from_fn(|c| lookup(&tables[c], pixel[c])),
        ),
        EqualizeMode::Brightness => equalize_with::<1, _>(
            pixels,
            blend,
            checkpoint,
            |[bins], pixel| bins[brightness_level(pixel).0 as usize] += 1,
            |[lut], pixel| {
                let rgb = [pixel[0], pixel[1], pixel[2]];
                if lut.identity {
                    return rgb;
                }
                let (bin, brightness) = brightness_level(pixel);
                let tone = lut.values[bin as usize];
                if brightness > 0. {
                    let scale = tone / brightness;
                    rgb.map(|v| v * scale)
                } else {
                    [tone; 3]
                }
            },
        ),
        EqualizeMode::POOLED_RGB => {
            let vote = |[bins]: &mut [[u32; 256]; 1], pixel: &[f32; 4]| {
                for &value in &pixel[..3] {
                    bins[quantize(value) as usize] += 1;
                }
            };
            equalize_with(pixels, blend, checkpoint, vote, |[lut], pixel| {
                std::array::from_fn(|c| lookup(lut, pixel[c]))
            })
        }
    }
}

/// Applies a grade to the complete raster, with no cancellation point.
///
/// Returns `false` only when the grade could not be applied; a valid grade
/// always succeeds, including on an empty frame.
#[must_use]
pub fn equalize_frame_f32(pixels: &mut [[f32; 4]], grade: &EqualizeGrade) -> bool {
    let mut checkpoint = || Ok::<(), std::convert::Infallible>(());
    apply_equalize_f32_controlled(pixels, grade, &mut checkpoint).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectRenderOp, EffectType};

    fn grade(mode: EqualizeMode, amount: f32) -> EqualizeGrade {
        EqualizeGrade::new(mode, amount).expect("valid grade")
    }

    fn apply(mut pixels: Vec<[f32; 4]>, grade: &EqualizeGrade) -> Vec<[f32; 4]> {
        assert!(equalize_frame_f32(&mut pixels, grade));
        pixels
    }

    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 1e-5,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_pixel_close(actual: [f32; 4], expected: [f32; 4]) {
        for channel in 0..4 {
            close(actual[channel], expected[channel]);
        }
    }

    fn bits(pixel: [f32; 4]) -> [u32; 4] {
        pixel.map(f32::to_bits)
    }

    #[test]
    fn modes_have_exact_keys_labels_and_defaults() {
        assert_eq!(EqualizeMode::ALL.len(), 3);
        assert_eq!(
            EqualizeMode::ALL.map(EqualizeMode::as_key),
            ["rgb", "brightness", "photoshop_style"]
        );
        assert_eq!(
            EqualizeMode::ALL.map(EqualizeMode::label),
            ["RGB", "亮度", "合并 RGB"]
        );
        for mode in EqualizeMode::ALL {
            assert_eq!(EqualizeMode::from_key(mode.as_key()), Some(mode));
        }
        assert_eq!(EqualizeMode::from_key("photoshop"), None);
        assert_eq!(EqualizeMode::from_key("RGB"), None);
        assert_eq!(EqualizeMode::from_key(""), None);
        assert_eq!(EqualizeMode::default(), EqualizeMode::PhotoshopStyle);
        let default_grade = EqualizeGrade::default();
        assert_eq!(default_grade.mode(), EqualizeMode::PhotoshopStyle);
        assert_eq!(default_grade.amount(), 100.0);
    }

    #[test]
    fn grade_validates_amount_and_reports_identity() {
        for amount in [0.0, 0.5, 50.0, 100.0] {
            assert!(EqualizeGrade::new(EqualizeMode::Rgb, amount).is_ok());
        }
        for amount in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.01,
            100.01,
            1.0e10,
        ] {
            assert_eq!(
                EqualizeGrade::new(EqualizeMode::Rgb, amount),
                Err(EqualizeError::Amount)
            );
        }
        assert_eq!(
            EqualizeError::Amount.to_string(),
            "equalize amount must be finite and within [0, 100]"
        );
        for mode in EqualizeMode::ALL {
            assert!(grade(mode, 0.0).is_identity());
            assert!(!grade(mode, 0.01).is_identity());
            assert!(!grade(mode, 100.0).is_identity());
        }
        assert_eq!(
            grade(EqualizeMode::Rgb, -0.0).amount().to_bits(),
            0.0_f32.to_bits()
        );
    }

    #[test]
    fn content_hash_tracks_mode_and_amount() {
        use std::collections::hash_map::DefaultHasher;

        let hash = |grade: EqualizeGrade| {
            let mut hasher = DefaultHasher::new();
            grade.hash(&mut hasher);
            hasher.finish()
        };
        let rgb = grade(EqualizeMode::Rgb, 50.0);
        assert_eq!(hash(rgb), hash(grade(EqualizeMode::Rgb, 50.0)));
        assert_ne!(hash(rgb), hash(grade(EqualizeMode::PhotoshopStyle, 50.0)));
        assert_ne!(hash(rgb), hash(grade(EqualizeMode::Rgb, 51.0)));
        assert_eq!(
            hash(grade(EqualizeMode::Rgb, 0.0)),
            hash(grade(EqualizeMode::Rgb, -0.0))
        );
    }

    #[test]
    fn two_level_ramp_maps_min_to_zero_and_max_to_one_in_every_mode() {
        let frame = vec![[0.2, 0.2, 0.2, 1.0], [0.8, 0.8, 0.8, 1.0]];
        for mode in EqualizeMode::ALL {
            let out = apply(frame.clone(), &grade(mode, 100.0));
            assert_eq!(bits(out[0]), bits([0.0, 0.0, 0.0, 1.0]));
            if mode == EqualizeMode::Brightness {
                // Brightness is multiplicative by the quantized luma, so the
                // brightest endpoint may differ from 1.0 by a few Float32 ulps.
                assert!(out[1].iter().all(|channel| (*channel - 1.0).abs() < 1e-6));
            } else {
                assert_eq!(bits(out[1]), bits([1.0, 1.0, 1.0, 1.0]));
            }
        }
    }

    #[test]
    fn flat_gray_image_is_exactly_identity_in_every_mode() {
        let frame = vec![
            [0.42, 0.42, 0.42, 1.0],
            [0.42, 0.42, 0.42, 0.25],
            [0.42, 0.42, 0.42, 0.0],
        ];
        for mode in EqualizeMode::ALL {
            let out = apply(frame.clone(), &grade(mode, 100.0));
            for (actual, expected) in out.iter().zip(&frame) {
                assert_eq!(bits(*actual), bits(*expected));
            }
        }
    }

    #[test]
    fn modes_differ_on_a_coloured_matrix() {
        let frame = vec![[0.2, 0.4, 0.8, 1.0], [0.6, 0.2, 0.4, 0.5]];

        // RGB: each channel uses its own two-sample histogram.
        let rgb = apply(frame.clone(), &grade(EqualizeMode::Rgb, 100.0));
        assert_eq!(bits(rgb[0]), bits([0.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(rgb[1]), bits([1.0, 0.0, 0.0, 0.5]));

        // Pooled counts are 2, 4, 5, 6 of 6 for bins
        // 51, 102, 153, 204, so the continuous LUT is 0, 0.5, 0.75, 1.
        let pooled = apply(frame.clone(), &grade(EqualizeMode::PhotoshopStyle, 100.0));
        assert_eq!(bits(pooled[0]), bits([0.0, 0.5, 1.0, 1.0]));
        assert_eq!(bits(pooled[1]), bits([0.75, 0.0, 0.5, 0.5]));
        assert_ne!(bits(pooled[0]), bits(rgb[0]));
        assert_ne!(bits(pooled[1]), bits(rgb[1]));

        // Brightness: luma bins 99 and 76 for the two pixels; the darker luma
        // maps to 0 and the brighter to 1, then RGB is scaled straight.
        let brightness = apply(frame.clone(), &grade(EqualizeMode::Brightness, 100.0));
        let bright_luma: f32 = (0.2126 * 51.0 + 0.7152 * 102.0 + 0.0722 * 204.0) / 255.0;
        let scale: f32 = 1.0 / bright_luma;
        let expected_bright = [
            (0.2 * scale).min(1.0),
            (0.4 * scale).min(1.0),
            (0.8 * scale).min(1.0),
            1.0,
        ];
        assert_pixel_close(brightness[0], expected_bright);
        // Confirm clamping actually happened on the bright green and blue.
        assert!(0.4 * scale > 1.0);
        assert_eq!(brightness[0][1], 1.0);
        assert_eq!(brightness[0][2], 1.0);
        assert_eq!(bits(brightness[1]), bits([0.0, 0.0, 0.0, 0.5]));
        assert_ne!(bits(brightness[0]), bits(rgb[0]));
        assert_ne!(bits(brightness[1]), bits(rgb[1]));
    }

    #[test]
    fn amount_zero_is_exact_identity_and_intermediate_is_a_lerp() {
        let extreme = vec![
            [-0.5, 1.5, 2.0, 1.0],
            [0.9, -0.2, 0.4, 0.35],
            [2.0, -1.0, 0.5, 0.0],
        ];
        for mode in EqualizeMode::ALL {
            let out = apply(extreme.clone(), &grade(mode, 0.0));
            for (actual, expected) in out.iter().zip(&extreme) {
                assert_eq!(bits(*actual), bits(*expected));
            }
        }

        let ramp = vec![
            [0.2, 0.2, 0.2, 1.0],
            [0.3, 0.3, 0.3, 1.0],
            [0.8, 0.8, 0.8, 1.0],
        ];
        let full = apply(ramp.clone(), &grade(EqualizeMode::Rgb, 100.0));
        assert_eq!(bits(full[0]), bits([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(bits(full[1]), bits([0.5, 0.5, 0.5, 1.0]));
        assert_eq!(bits(full[2]), bits([1.0, 1.0, 1.0, 1.0]));

        let half = apply(ramp.clone(), &grade(EqualizeMode::Rgb, 50.0));
        assert_pixel_close(half[0], [0.1, 0.1, 0.1, 1.0]);
        assert_pixel_close(half[1], [0.4, 0.4, 0.4, 1.0]);
        assert_pixel_close(half[2], [0.9, 0.9, 0.9, 1.0]);

        let quarter = apply(ramp, &grade(EqualizeMode::Rgb, 25.0));
        assert_pixel_close(quarter[1], [0.35, 0.35, 0.35, 1.0]);
    }

    #[test]
    fn out_of_gamut_is_clamped_for_binning_and_nonzero_output() {
        let frame = vec![
            [-0.5, 2.0, 0.2, 1.0],
            [0.8, 0.8, 0.8, 1.0],
            [2.0, -1.0, 0.5, 0.0],
        ];
        let full = apply(frame.clone(), &grade(EqualizeMode::Rgb, 100.0));
        assert_eq!(bits(full[0]), bits([0.0, 1.0, 0.0, 1.0]));
        assert_eq!(bits(full[1]), bits([1.0, 0.0, 1.0, 1.0]));
        // Uncovered pixels are never clamped or touched.
        assert_eq!(bits(full[2]), bits(frame[2]));

        let half = apply(frame, &grade(EqualizeMode::Rgb, 50.0));
        assert_pixel_close(half[0], [0.0, 1.0, 0.1, 1.0]);
        assert_pixel_close(half[1], [0.9, 0.4, 0.9, 1.0]);
        assert_eq!(bits(half[2]), bits([2.0, -1.0, 0.5, 0.0]));
    }

    #[test]
    fn alpha_zero_is_ignored_and_partial_alpha_is_processed_and_preserved() {
        let frame = vec![
            [0.1, 0.1, 0.1, 1.0],
            [0.9, 0.9, 0.9, 0.0],
            [0.9, 0.9, 0.9, 0.25],
            [0.5, 0.5, 0.5, 0.75],
        ];
        for mode in EqualizeMode::ALL {
            let out = apply(frame.clone(), &grade(mode, 100.0));
            for (actual, expected) in out.iter().zip(&frame) {
                assert_eq!(actual[3].to_bits(), expected[3].to_bits());
            }
            // The alpha=0 pixel is outside the histogram: with only 0.1, 0.5
            // and 0.9 covered gray levels it does not change the pooled CDF.
            assert_eq!(bits(out[1]), bits(frame[1]));
            assert_ne!(out[2][0].to_bits(), frame[2][0].to_bits());
        }
        // The excluded alpha=0 pixel did not enter the histogram: its mid-tone
        // value is not one of the three covered levels' bins.
        let rgb = apply(frame, &grade(EqualizeMode::Rgb, 100.0));
        assert_eq!(bits(rgb[2]), bits([1.0, 1.0, 1.0, 0.25]));
        assert_eq!(bits(rgb[3]), bits([0.5, 0.5, 0.5, 0.75]));
    }

    #[test]
    fn rgb_degenerate_channel_keeps_its_within_bin_detail() {
        let frame = vec![[0.2, 0.501, 0.8, 1.0], [0.8, 0.503, 0.2, 1.0]];
        let out = apply(frame.clone(), &grade(EqualizeMode::Rgb, 100.0));
        assert_eq!(out[0][1].to_bits(), 0.501_f32.to_bits());
        assert_eq!(out[1][1].to_bits(), 0.503_f32.to_bits());
        assert_eq!(bits(out[0]), bits([0.0, 0.501, 1.0, 1.0]));
        assert_eq!(bits(out[1]), bits([1.0, 0.503, 0.0, 1.0]));
        // Brightness has one covered luma bin per pixel; both differ, so this
        // likewise follows the two-level luma ramp rather than a channel LUT.
        let brightness = apply(frame.clone(), &grade(EqualizeMode::Brightness, 100.0));
        assert_eq!(bits(brightness[0]), bits([0.0, 0.0, 0.0, 1.0]));
        let bright_luma = (0.2126 * 204.0 + 0.7152 * 128.0 + 0.0722 * 51.0) / 255.0;
        assert_eq!(brightness[1][0], 1.0);
        close(brightness[1][1], 0.503 / bright_luma);
        close(brightness[1][2], 0.2 / bright_luma);
        // Pooled mode equalizes the constant green channel because its pooled
        // histogram also contains the varying red and blue samples.
        let pooled = apply(frame, &grade(EqualizeMode::PhotoshopStyle, 100.0));
        assert_eq!(bits(pooled[0]), bits([0.0, 0.5, 1.0, 1.0]));
        assert_eq!(bits(pooled[1]), bits([1.0, 0.5, 0.0, 1.0]));
    }

    #[test]
    fn single_active_sample_and_empty_coverage_are_identity_or_pooled_as_designed() {
        let pair = vec![[0.3, 0.6, 0.9, 1.0], [0.2, 0.4, 0.8, 0.0]];
        for mode in [EqualizeMode::Rgb, EqualizeMode::Brightness] {
            let out = apply(pair.clone(), &grade(mode, 100.0));
            assert_eq!(bits(out[0]), bits(pair[0]));
            assert_eq!(bits(out[1]), bits(pair[1]));
        }
        // The pooled histogram of one coloured pixel contains three distinct
        // samples, so it maps its lowest/middle/highest channel to 0/0.5/1.
        let pooled = apply(pair.clone(), &grade(EqualizeMode::PhotoshopStyle, 100.0));
        assert_eq!(bits(pooled[0]), bits([0.0, 0.5, 1.0, 1.0]));
        assert_eq!(bits(pooled[1]), bits(pair[1]));

        let empty = vec![[2.0, -1.0, 0.5, 0.0], [0.1, 0.2, 0.3, -0.5]];
        for mode in EqualizeMode::ALL {
            let out = apply(empty.clone(), &grade(mode, 100.0));
            for (actual, expected) in out.iter().zip(&empty) {
                assert_eq!(bits(*actual), bits(*expected));
            }
        }
    }

    #[test]
    fn wide_raster_is_equalized_from_one_global_histogram() {
        // More than twice a checkpoint chunk and wider than a typical render
        // tile: a per-tile CDF would give different endpoints.
        let width = 8192_usize;
        let height = 4_usize;
        let count = width * height;
        let mut frame: Vec<[f32; 4]> = (0..count)
            .map(|index| {
                let value = index as f32 / (count - 1) as f32;
                [value, value, value, 1.0]
            })
            .collect();
        // Leave one uncovered bright pixel in the middle; it must not enter the
        // histogram and must stay untouched.
        frame[count / 2] = [1.0, 1.0, 1.0, 0.0];
        let first = frame[0];
        let last = frame[count - 1];
        let mut out = frame.clone();
        assert!(equalize_frame_f32(
            &mut out,
            &grade(EqualizeMode::Rgb, 100.0)
        ));
        assert_eq!(bits(out[0]), bits([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(bits(out[count - 1]), bits([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(bits(out[count / 2]), bits([1.0, 1.0, 1.0, 0.0]));
        assert_eq!(out[0][3].to_bits(), first[3].to_bits());
        assert_eq!(out[count - 1][3].to_bits(), last[3].to_bits());
        // Every covered sample follows the single global LUT.
        let covered = (count - 1) as u64;
        let mut histogram = [0_u64; 256];
        for pixel in frame.iter().filter(|pixel| pixel[3] > 0.0) {
            histogram[quantize(pixel[0]) as usize] += 1;
        }
        let lut = EqualizeLut::from_histogram(&histogram, covered);
        for (index, actual) in out.iter().enumerate() {
            if index == count / 2 {
                continue;
            }
            let expected = lut.values[quantize(frame[index][0]) as usize];
            assert!(
                (actual[0] - expected).abs() <= 1e-6,
                "sample {index}: expected {expected}, got {}",
                actual[0]
            );
        }
    }

    #[test]
    fn mapping_is_deterministic_and_keeps_float_precision() {
        let frame = vec![[0.2, 0.4, 0.8, 1.0], [0.6, 0.2, 0.4, 0.5]];
        let grade = grade(EqualizeMode::PhotoshopStyle, 100.0);
        let first = apply(frame.clone(), &grade);
        let second = apply(frame.clone(), &grade);
        assert_eq!(bits(first[0]), bits(second[0]));
        assert_eq!(bits(first[1]), bits(second[1]));
        // The pooled LUT's 0.5 and 0.75 outputs are continuous mappings, not
        // rounded 8-bit levels.
        assert_eq!(first[0][1].to_bits(), 0.5_f32.to_bits());
        assert_eq!(first[1][0].to_bits(), 0.75_f32.to_bits());
        assert_ne!(first[1][0].to_bits(), (191.0_f32 / 255.0).to_bits());
    }

    #[test]
    fn cancellation_is_observed_during_the_frame_passes() {
        let mut frame = vec![[0.2, 0.4, 0.8, 1.0]; CHECKPOINT_STRIDE + 1];
        let mut calls = 0_usize;
        let mut checkpoint = || {
            calls += 1;
            if calls > 1 {
                Err(calls)
            } else {
                Ok(())
            }
        };
        let result = apply_equalize_f32_controlled(
            &mut frame,
            &grade(EqualizeMode::Rgb, 100.0),
            &mut checkpoint,
        );
        assert!(result.is_err());
        assert!(calls >= 2);
    }

    #[test]
    fn equalize_parallel_tables_cover_the_last_partial_chunk_exactly() {
        let mut pixels: Vec<_> = (0..CHECKPOINT_STRIDE * 10 + 3)
            .map(|i| {
                let value = (i % 257) as f32 / 256.;
                [value, value, value, if i % 11 == 0 { 0. } else { 0.25 }]
            })
            .collect();
        let mut counts = [0u64; 256];
        for pixel in &pixels {
            if pixel[3] > 0. {
                counts[quantize(pixel[0]) as usize] += 1;
            }
        }
        let lut = EqualizeLut::from_histogram(&counts, counts.iter().sum());
        let original = pixels.clone();
        assert!(equalize_frame_f32(&mut pixels, &EqualizeGrade::default()));
        for (old, new) in original.iter().zip(pixels) {
            if old[3] == 0. {
                assert_eq!(*old, new);
            } else {
                let expected = lut.values[quantize(old[0]) as usize];
                assert_eq!(new, [expected, expected, expected, old[3]]);
            }
        }
    }

    #[test]
    fn equalize_controls_match_the_scan_count_and_blend() {
        for (i, mode) in EqualizeMode::ALL.into_iter().enumerate() {
            let grade = grade(mode, 62.5);
            assert_eq!(
                grade.gpu_controls(),
                [i as u32, 0.625f32.to_bits(), if i == 0 { 3 } else { 1 }, 0]
            );
        }
    }

    #[test]
    fn schema_pins_two_authored_parts_and_three_explicit_modes() {
        use crate::EffectType;
        use mondrian_core::automation::{ParameterUnit, PropertyValue};

        let definition = crate::effect_definition(&EffectType::Equalize).expect("definition");
        let properties = definition.default_properties();
        assert_eq!(properties.iter().count(), 2);

        let mode = properties
            .property(&EffectType::Equalize.property_path("mode"))
            .expect("mode property");
        assert_eq!(mode.descriptor.display_name, "色调均化");
        assert_eq!(
            mode.descriptor.ui_metadata.group_name.as_deref(),
            Some("色调均化")
        );
        assert_eq!(mode.descriptor.ui_metadata.display_order, Some(0));
        assert_eq!(mode.descriptor.schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            mode.descriptor.schema.default_value,
            PropertyValue::Enum("photoshop_style".into())
        );
        assert_eq!(
            mode.descriptor
                .schema
                .enum_options
                .iter()
                .map(|option| option.key.as_str())
                .collect::<Vec<_>>(),
            ["rgb", "brightness", "photoshop_style"]
        );
        for (option, suffix) in
            mode.descriptor
                .schema
                .enum_options
                .iter()
                .zip(["rgb", "brightness", "pooled_rgb"])
        {
            assert_eq!(
                option.message_id,
                format!("mondrian.effect.equalize.mode.{suffix}")
            );
        }

        let amount = properties
            .property(&EffectType::Equalize.property_path("amount"))
            .expect("amount property");
        assert_eq!(amount.descriptor.display_name, "色调均化量");
        assert_eq!(
            amount.descriptor.ui_metadata.group_name.as_deref(),
            Some("色调均化")
        );
        assert_eq!(amount.descriptor.ui_metadata.display_order, Some(1));
        assert_eq!(amount.descriptor.schema.unit, ParameterUnit::Unitless);
        assert_eq!(
            amount.descriptor.schema.default_value,
            PropertyValue::Float(100.0)
        );
        let numeric = amount.descriptor.schema.numeric.as_ref().expect("bounded amount");
        let contract = numeric.first().expect("one numeric channel");
        assert_eq!(contract.hard_range.min, 0.0);
        assert_eq!(contract.hard_range.max, 100.0);
        assert_eq!(contract.step, Some(0.1));
    }

    #[test]
    fn equalize_legacy_mode_metadata_round_trips_and_rejects_unrelated_changes() {
        use crate::{compile_clip_effect_graph, instantiate_effect_node, EffectNode};
        use mondrian_core::{TimelineTime, WorkingColorSpace};
        let mut effect = instantiate_effect_node(EffectType::Equalize).unwrap();
        let path = EffectType::Equalize.property_path("mode");
        let mut property = effect.properties.property(&path).unwrap().clone();
        let pooled = EqualizeMode::POOLED_RGB;
        let option = property.descriptor.schema.enum_options.last_mut().unwrap();
        option.display_name = pooled.legacy_label().to_owned();
        option.message_id = format!("mondrian.effect.equalize.mode.{}", pooled.as_key());
        effect.properties.upsert(property.clone());
        let encoded = serde_json::to_string(&effect).unwrap();
        let restored: EffectNode = serde_json::from_str(&encoded).unwrap();
        let compile = |node: &EffectNode| {
            compile_clip_effect_graph(
                std::slice::from_ref(node),
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
        };
        assert!(!compile(&restored).unwrap().graph().is_identity());
        assert_eq!(restored, effect);
        property.descriptor.schema.enum_options[0].message_id.push_str(".invalid");
        effect.properties.upsert(property);
        assert!(compile(&effect).is_err());
    }

    #[test]
    fn compiled_default_is_equalize_and_amount_zero_is_the_exact_identity() {
        use crate::{
            compile_clip_effect_graph, instantiate_effect_node, EffectGraphNodeKind, EffectNode,
        };
        use mondrian_core::{PropertyValue, TimelineTime, WorkingColorSpace};

        let equalize = EffectType::Equalize;
        let mut effect = instantiate_effect_node(equalize.clone()).expect("instantiate");
        let compile = |effect: &EffectNode| {
            compile_clip_effect_graph(
                std::slice::from_ref(effect),
                &[],
                TimelineTime::ZERO,
                WorkingColorSpace::LinearRec709,
            )
            .expect("compile equalize")
        };
        let default = compile(&effect);
        let grade = default
            .graph()
            .nodes
            .iter()
            .find_map(|node| match node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Equalize { grade }, ..
                } => Some(grade),
                _ => None,
            })
            .expect("one equalize render node");
        assert_eq!(grade, EqualizeGrade::default());
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&EffectRenderOp::Equalize { grade }),
            0
        );
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&default).unwrap();
        assert!(
            matches!(pipeline.stages(), [crate::EffectGpuStage::Spatial {
            pass:crate::EffectGpuSpatialPass::Equalize { grade: packed }, ..
        }] if *packed==grade)
        );

        effect
            .set_static_value_by_parameter(
                &equalize.parameter_id("amount").expect("amount id"),
                PropertyValue::Float(0.0),
            )
            .expect("zero amount is valid");
        let zero = compile(&effect);
        assert!(zero.graph().is_identity());
        assert!(!default.graph().is_identity());

        let mut other_mode = effect.clone();
        other_mode
            .set_static_value_by_parameter(
                &equalize.parameter_id("mode").expect("mode id"),
                PropertyValue::Enum("rgb".into()),
            )
            .expect("rgb is valid");
        let zero_rgb = compile(&other_mode);
        assert!(zero_rgb.graph().is_identity());
        other_mode
            .set_static_value_by_parameter(
                &equalize.parameter_id("amount").expect("amount id"),
                PropertyValue::Float(35.0),
            )
            .expect("35 is valid");
        let rgb_35 = compile(&other_mode);
        assert_ne!(
            default.semantic_fingerprint(),
            rgb_35.semantic_fingerprint(),
            "mode and amount participate in the graph identity"
        );
        assert_ne!(zero.semantic_fingerprint(), rgb_35.semantic_fingerprint());
    }

    #[test]
    fn unknown_mode_and_out_of_range_amount_fail_closed() {
        use crate::{compile_clip_effect_graph, instantiate_effect_node, EffectGraphBuildError};
        use mondrian_core::automation::PropertyMutation;
        use mondrian_core::{PropertyHost, PropertyValue, TimelineTime, WorkingColorSpace};

        let equalize = EffectType::Equalize;
        let mut bad_mode = instantiate_effect_node(equalize.clone()).expect("instantiate");
        let rejected = bad_mode
            .set_static_value_by_parameter(
                &equalize.parameter_id("mode").expect("mode id"),
                PropertyValue::Enum("lab".into()),
            )
            .expect_err("unknown enum keys are rejected by the authoring contract");
        assert!(format!("{rejected:?}").contains("lab"));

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

        let clean = instantiate_effect_node(equalize.clone()).expect("instantiate");
        let mut document = serde_json::to_value(clean).expect("serialize");
        overwrite_static_value(
            &mut document,
            "equalize.mode",
            serde_json::json!({"Enum": "lab"}),
        );
        let tampered: crate::EffectNode =
            serde_json::from_value(document).expect("reopen tampered node");
        let error = compile_clip_effect_graph(
            std::slice::from_ref(&tampered),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect_err("undeclared mode must not compile");
        assert!(matches!(
            error,
            EffectGraphBuildError::InvalidAuthorState { ref reason, .. }
                if reason.contains("lab")
        ));

        let mut bad_amount = instantiate_effect_node(equalize.clone()).expect("instantiate");
        let error = bad_amount
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: equalize.property_path("amount"),
                value: PropertyValue::Float(101.0),
            })
            .expect_err("101 percent is outside the bounded contract");
        let _ = error;

        for amount in [0.0, 100.0] {
            let mut boundary = instantiate_effect_node(equalize.clone()).expect("instantiate");
            boundary
                .set_static_value_by_parameter(
                    &equalize.parameter_id("amount").expect("amount id"),
                    PropertyValue::Float(amount),
                )
                .unwrap_or_else(|error| panic!("{amount} must be accepted: {error:?}"));
        }
    }

    #[test]
    fn compiled_execution_is_bit_identical_to_the_kernel_and_refuses_a_partial_region() {
        use crate::{
            apply_compiled_effect_graph_rgba_f32, compile_clip_effect_graph,
            instantiate_effect_node, EffectColorDomain, EffectFloatFrameView, EffectFrameExtent,
            EffectValueFormat, EffectWorkingPrecision,
        };
        use mondrian_core::{
            ColorFrameAlpha, ImageSampling, PropertyValue, TimelineTime, WorkingColorSpace,
        };
        use std::convert::Infallible;

        let equalize = EffectType::Equalize;
        let mut effect = instantiate_effect_node(equalize.clone()).expect("instantiate");
        effect
            .set_static_value_by_parameter(
                &equalize.parameter_id("mode").expect("mode id"),
                PropertyValue::Enum("brightness".into()),
            )
            .expect("brightness is valid");
        effect
            .set_static_value_by_parameter(
                &equalize.parameter_id("amount").expect("amount id"),
                PropertyValue::Float(63.5),
            )
            .expect("fractional amount is valid");
        let compiled = compile_clip_effect_graph(
            std::slice::from_ref(&effect),
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .expect("compiled equalize");
        let pixels = vec![
            [0.12, 0.64, 0.35, 1.0],
            [0.87, 0.25, 0.5, 0.4],
            [2.0, -0.3, 0.9, 0.2],
            [0.4, 0.4, 0.4, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.8, 0.1, 0.2, 0.0],
            [0.25, 0.99, 0.73, 1.0],
            [0.33, 0.33, 0.33, 0.05],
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
        assert!(equalize_frame_f32(
            &mut expected,
            &grade(EqualizeMode::Brightness, 63.5)
        ));
        assert_eq!(
            output.pixels().iter().map(|pixel| bits(*pixel)).collect::<Vec<_>>(),
            expected.iter().map(|pixel| bits(*pixel)).collect::<Vec<_>>()
        );
        let mut region = vec![[0.2, 0.4, 0.8, 1.0]; 4];
        let before = region.clone();
        let supported = crate::adjustment::apply_render_op_f32_region_controlled(
            &mut region,
            crate::adjustment::EffectRasterRegion::new(4, 4, 0, 0, 2, 2),
            ImageSampling::UNIT_SQUARE,
            &EffectRenderOp::Equalize { grade: EqualizeGrade::default() },
            0,
            &mut || Ok::<(), Infallible>(()),
        )
        .expect("partial-region dispatch must not fail");
        assert!(!supported, "global histogram must require the whole raster");
        assert_eq!(bits(region[0]), bits(before[0]));
    }

    #[test]
    fn render_op_hash_and_shape_are_pinned_and_distinguish_each_control() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn op(mode: EqualizeMode, amount: f32) -> EffectRenderOp {
            EffectRenderOp::Equalize { grade: grade(mode, amount) }
        }
        fn hash(op: &EffectRenderOp) -> u64 {
            let mut state = DefaultHasher::new();
            op.hash_signature(&mut state);
            state.finish()
        }
        let base = op(EqualizeMode::PhotoshopStyle, 100.0);
        assert_eq!(
            crate::heterogeneous_execution::effect_operation_shape_tag(&base),
            177
        );
        let grade = EqualizeGrade::default();
        let mut expected = DefaultHasher::new();
        177u8.hash(&mut expected);
        grade.hash(&mut expected);
        assert_eq!(hash(&base), expected.finish());

        let mut hashes = std::collections::HashSet::new();
        for (mode, amount) in [
            (EqualizeMode::PhotoshopStyle, 100.0),
            (EqualizeMode::Rgb, 100.0),
            (EqualizeMode::Brightness, 100.0),
            (EqualizeMode::PhotoshopStyle, 99.5),
        ] {
            assert!(hashes.insert(hash(&op(mode, amount))));
        }
    }
}
