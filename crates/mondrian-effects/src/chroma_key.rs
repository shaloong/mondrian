//! Luminance-independent chromaticity key selection for scene-linear RGB.

use mondrian_core::Color;

use crate::coverage::has_positive_coverage;

/// Validated color-key controls shared by graph execution and cache identity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedChromaKey {
    target: [f32; 3],
    similarity: f32,
    edge_softness: f32,
}

impl PreparedChromaKey {
    /// Prepare a non-black finite key color and bounded similarity controls.
    pub fn new(color: Color, similarity: f32, edge_softness: f32) -> Result<Self, ChromaKeyError> {
        let rgb = [color.r, color.g, color.b];
        if rgb.iter().any(|channel| !channel.is_finite() || *channel < 0.0) {
            return Err(ChromaKeyError::InvalidColor);
        }
        let sum = f64::from(rgb[0]) + f64::from(rgb[1]) + f64::from(rgb[2]);
        if sum <= 1.0e-8 {
            return Err(ChromaKeyError::AchromaticBlack);
        }
        if !similarity.is_finite() || !(0.0..=1.0).contains(&similarity) {
            return Err(ChromaKeyError::Similarity);
        }
        if !edge_softness.is_finite() || !(0.0..=1.0).contains(&edge_softness) {
            return Err(ChromaKeyError::EdgeSoftness);
        }
        let target = rgb.map(|channel| (f64::from(channel) / sum) as f32);
        Ok(Self { target, similarity, edge_softness })
    }

    /// Coverage of the selected key color before the graph Mask inverts it.
    pub fn matte(self, rgb: [f32; 3]) -> f32 {
        if rgb.iter().any(|channel| !channel.is_finite()) {
            return 0.0;
        }
        let positive = rgb.map(|channel| channel.max(0.0));
        let sum = f64::from(positive[0]) + f64::from(positive[1]) + f64::from(positive[2]);
        if sum <= 1.0e-8 {
            return 0.0;
        }
        let coordinate = positive.map(|channel| (f64::from(channel) / sum) as f32);
        let distance = coordinate
            .into_iter()
            .zip(self.target)
            .map(|(actual, target)| (actual - target).powi(2))
            .sum::<f32>()
            .sqrt();
        let outer = self.similarity + self.edge_softness;
        let selection = if outer <= self.similarity {
            f32::from(distance <= self.similarity)
        } else {
            let t = ((distance - self.similarity) / self.edge_softness).clamp(0.0, 1.0);
            1.0 - t * t * (3.0 - 2.0 * t)
        };
        selection.clamp(0.0, 1.0)
    }

    /// Straight RGB target, edge controls and output selection. A missing
    /// inversion flag requests the standalone AlphaMask for downstream nodes.
    pub fn gpu_controls(self, apply_inverted: Option<bool>) -> [[f32; 4]; 3] {
        let [r, g, b, similarity, blend] = self.controls();
        let output = match apply_inverted {
            None => 0.,
            Some(false) => 1.,
            Some(true) => 2.,
        };
        [
            [r, g, b, similarity],
            [blend, 0., 0., 0.],
            [output, 0., 0., 0.],
        ]
    }

    /// Exact controls included in compiled graph and cache identity.
    pub const fn controls(self) -> [f32; 5] {
        [
            self.target[0],
            self.target[1],
            self.target[2],
            self.similarity,
            self.edge_softness,
        ]
    }
}

/// Write an independent AlphaMask. Work is partitioned by pixels, not rows,
/// so very wide frames remain interruptible without allocating another image.
pub(crate) fn apply_selection_controlled<E>(
    output: &mut [[f32; 4]],
    select: impl Fn([f32; 4]) -> f32 + Sync,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    checkpoint()?;
    crate::parallel::render_controlled::<8192, _, std::convert::Infallible, _>(
        output,
        |_, chunk| {
            for pixel in chunk {
                *pixel = [0., 0., 0., select(*pixel)];
            }
            Ok(())
        },
        |never| match never {},
        &mut *checkpoint,
    )?;
    checkpoint()?;
    Ok(true)
}

/// Edge anti-aliasing amount for the workbook Chroma Key dialect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ChromaKeySmoothing {
    /// Sharp matte, no extra feather node.
    #[default]
    None,
    /// One-pixel matte anti-alias radius.
    Low,
    /// Two-pixel matte anti-alias radius.
    High,
}

impl ChromaKeySmoothing {
    /// Every smoothing key in semantic/menu order (native menu: None|Low|High).
    pub const ALL: [Self; 3] = [Self::None, Self::Low, Self::High];

    /// Stable serialized key, independent of translated labels.
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::High => "high",
        }
    }

    /// Parse an exact stable key.
    pub fn from_key(key: &str) -> Result<Self, ChromaKeyError> {
        match key {
            "none" => Ok(Self::None),
            "low" => Ok(Self::Low),
            "high" => Ok(Self::High),
            _ => Err(ChromaKeyError::Smoothing(key.to_owned())),
        }
    }

    /// Existing AlphaMask matte-feather radius selected for this level.
    pub const fn feather_radius(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Low => 1.0,
            Self::High => 2.0,
        }
    }

    const fn semantic_code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Low => 1,
            Self::High => 2,
        }
    }
}

/// Validated six-control workbook Chroma Key prepared state.
///
/// `base` preserves the original chromaticity selection. `threshold` and
/// `cutoff` shape the retained shadow coverage after that selection. Smoothing
/// is applied by the existing AlphaMask matte-feather node owned by the graph
/// builder, so it is represented here by its validated radius level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreparedChromaKeyWorkbook {
    base: PreparedChromaKey,
    threshold_level: f32,
    cutoff_level: f32,
    smoothing: ChromaKeySmoothing,
}

impl PreparedChromaKeyWorkbook {
    /// Validate all six authored workbook controls.
    pub fn new(
        color: Color,
        similarity: f32,
        blend: f32,
        threshold_levels: f32,
        cutoff_levels: f32,
        smoothing_key: &str,
    ) -> Result<Self, ChromaKeyError> {
        let base = PreparedChromaKey::new(color, similarity, blend)?;
        if !threshold_levels.is_finite() || !(0.0..=255.0).contains(&threshold_levels) {
            return Err(ChromaKeyError::ThresholdLevels(threshold_levels));
        }
        if !cutoff_levels.is_finite() || !(0.0..=255.0).contains(&cutoff_levels) {
            return Err(ChromaKeyError::CutoffLevels(cutoff_levels));
        }
        let smoothing = ChromaKeySmoothing::from_key(smoothing_key)?;
        Ok(Self {
            base,
            threshold_level: canonical_zero(threshold_levels),
            cutoff_level: canonical_zero(cutoff_levels),
            smoothing,
        })
    }

    /// Validated threshold in authored 0..255 code levels.
    pub const fn threshold_level(self) -> f32 {
        self.threshold_level
    }

    /// Validated cutoff in authored 0..255 code levels.
    pub const fn cutoff_level(self) -> f32 {
        self.cutoff_level
    }

    /// Validated smoothing menu choice.
    pub const fn smoothing(self) -> ChromaKeySmoothing {
        self.smoothing
    }

    /// Radius to pass to the existing graph matte-feather builder.
    pub const fn smoothing_feather_radius(self) -> f32 {
        self.smoothing.feather_radius()
    }

    /// Shared selection layout. Feather is an independent graph operation.
    pub fn gpu_controls(self, apply_inverted: Option<bool>) -> [[f32; 4]; 3] {
        let mut controls = self.base.gpu_controls(apply_inverted);
        controls[1][1] = self.threshold_level / 255.;
        controls[1][2] = self.cutoff_level / 255.;
        controls[1][3] = 1.;
        controls
    }

    /// Workbook matte selection for one straight RGBA sample: 1 means fully
    /// selected (the following graph Mask inverts it and removes coverage).
    ///
    /// Zero/non-positive alpha produces an empty selection so hidden RGB can
    /// never seed the spatial smoothing of adjacent visible pixels. For
    /// positive alpha, threshold lifts the minimum retained shadow coverage,
    /// then cutoff subtracts the shadow black point:
    ///
    /// `a0 = 1 - raw; a1 = max(a0, threshold/255);`
    /// `a2 = clamp((a1 - cutoff/255) / (1 - cutoff/255), 0, 1)` (0 at cutoff=1)
    ///
    /// with neutral threshold=0/cutoff=0 returning `1 - raw = a0`.
    pub fn selection(self, rgba: [f32; 4]) -> f32 {
        if !has_positive_coverage(rgba[3]) {
            return 0.0;
        }
        let raw = self.base.matte([rgba[0], rgba[1], rgba[2]]);
        let retained = 1.0 - raw;
        let threshold = self.threshold_level / 255.0;
        let cutoff = self.cutoff_level / 255.0;
        let lifted = retained.max(threshold);
        let shaped = if cutoff >= 1.0 {
            0.0
        } else {
            ((lifted - cutoff) / (1.0 - cutoff)).clamp(0.0, 1.0)
        };
        canonical_zero(1.0 - shaped)
    }

    /// Stable deterministic fingerprint for operation identity and cache tests.
    ///
    /// FNV-1a over `mondrian.chroma-key-workbook.v1`, a zero separator, the
    /// normalized target RGB bits, similarity, blend, threshold and cutoff
    /// canonical f32 bits, and the smoothing semantic discriminant.
    pub fn semantic_fingerprint(self) -> u64 {
        const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        fn write(mut hash: u64, bytes: &[u8]) -> u64 {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(PRIME);
            }
            hash
        }
        let control_bits = [
            self.base.target[0],
            self.base.target[1],
            self.base.target[2],
            self.base.similarity,
            self.base.edge_softness,
            self.threshold_level,
            self.cutoff_level,
        ];
        let mut hash = write(OFFSET, b"mondrian.chroma-key-workbook.v1");
        hash = write(hash, &[0, self.smoothing.semantic_code()]);
        for value in control_bits {
            hash = write(hash, &value.to_bits().to_le_bytes());
        }
        hash
    }
}

fn canonical_zero(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Invalid authored chroma-key control.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ChromaKeyError {
    /// Key color has a negative or non-finite channel.
    #[error("chroma key color must have finite nonnegative RGB channels")]
    InvalidColor,
    /// Black has no chromaticity; use a luminance key instead.
    #[error("black has no chromaticity; use Luma Key for black")]
    AchromaticBlack,
    /// Similarity is outside the authored range.
    #[error("chroma key similarity must be finite and within [0, 1]")]
    Similarity,
    /// Edge softness is outside the authored range.
    #[error("chroma key edge softness must be finite and within [0, 1]")]
    EdgeSoftness,
    /// Workbook threshold is outside its authored range.
    #[error("chroma key threshold {0} must be finite and within [0, 255]")]
    ThresholdLevels(f32),
    /// Workbook cutoff is outside its authored range.
    #[error("chroma key cutoff {0} must be finite and within [0, 255]")]
    CutoffLevels(f32),
    /// Workbook smoothing is not one of the stable menu keys.
    #[error("chroma key smoothing must be one of none, low or high")]
    Smoothing(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn green_screen_match_is_independent_of_luminance() {
        let key = PreparedChromaKey::new(Color::from_hex(0x00FF00), 0.2, 0.1).expect("green key");
        assert_eq!(key.matte([0.0, 0.1, 0.0]), 1.0);
        assert_eq!(key.matte([0.0, 2.0, 0.0]), 1.0);
        assert_eq!(key.matte([2.0, 0.0, 0.0]), 0.0);
        assert_eq!(key.matte([0.0, 0.0, 0.0]), 0.0);
    }

    #[test]
    fn chroma_key_selection_is_interruptible_and_preserves_tiny_coverage() {
        let key = workbook(Color::from_hex(0x00ff00), 0., 0., 127.5, 0., "high");
        assert_eq!(
            key.gpu_controls(None),
            [[0., 1., 0., 0.], [0., 0.5, 0., 1.], [0.; 4],]
        );
        assert_eq!(key.gpu_controls(Some(false))[2][0], 1.);
        assert_eq!(key.gpu_controls(Some(true))[2][0], 2.);
        let original = [0., 1., 0., 1e-20];
        let mut frame = vec![original; 8192 * 17 + 1];
        assert_eq!(
            apply_selection_controlled(&mut frame, |p| key.selection(p), &mut || Err("cancelled")),
            Err("cancelled")
        );
        assert!(frame.iter().all(|p| *p == original));
        frame[3][3] = 0.;
        let mut polls = 0;
        apply_selection_controlled(&mut frame, |p| key.selection(p), &mut || {
            polls += 1;
            Ok::<_, ()>(())
        })
        .unwrap();
        assert!(polls >= 17);
        assert_eq!(frame[3], [0.; 4]);
        assert_eq!(frame.last(), Some(&[0., 0., 0., 0.5]));
        assert!(frame.iter().enumerate().all(|(i, p)| i == 3 || *p == [0., 0., 0., 0.5]));
    }

    #[test]
    fn black_key_color_is_rejected() {
        assert_eq!(
            PreparedChromaKey::new(Color::BLACK, 0.2, 0.1),
            Err(ChromaKeyError::AchromaticBlack),
        );
    }

    fn workbook(
        color: Color,
        similarity: f32,
        blend: f32,
        threshold: f32,
        cutoff: f32,
        smoothing: &str,
    ) -> PreparedChromaKeyWorkbook {
        PreparedChromaKeyWorkbook::new(color, similarity, blend, threshold, cutoff, smoothing)
            .expect("valid workbook controls")
    }

    #[test]
    fn workbook_smoothing_keys_are_stable_and_bounded() {
        for (key, radius) in [("none", 0.0), ("low", 1.0), ("high", 2.0)] {
            let parsed = ChromaKeySmoothing::from_key(key).expect("known smoothing key");
            assert_eq!(parsed.key(), key);
            assert_eq!(parsed.feather_radius(), radius);
        }
        assert_eq!(ChromaKeySmoothing::default(), ChromaKeySmoothing::None);
        assert!(matches!(
            ChromaKeySmoothing::from_key("Low"),
            Err(ChromaKeyError::Smoothing(key)) if key == "Low"
        ));
        assert!(matches!(
            ChromaKeySmoothing::from_key("medium"),
            Err(ChromaKeyError::Smoothing(_))
        ));
    }

    #[test]
    fn workbook_validates_range_and_reports_the_parameter() {
        let green = Color::from_hex(0x00FF00);
        for value in [-0.01, 255.01, f32::NAN, f32::INFINITY] {
            assert!(matches!(
                PreparedChromaKeyWorkbook::new(green, 0.2, 0.1, value, 0.0, "none"),
                Err(ChromaKeyError::ThresholdLevels(_))
            ));
            assert!(matches!(
                PreparedChromaKeyWorkbook::new(green, 0.2, 0.1, 0.0, value, "none"),
                Err(ChromaKeyError::CutoffLevels(_))
            ));
        }
        assert!(matches!(
            PreparedChromaKeyWorkbook::new(green, 0.2, 0.1, 0.0, 0.0, "unknown"),
            Err(ChromaKeyError::Smoothing(_))
        ));
        assert!(PreparedChromaKeyWorkbook::new(Color::BLACK, 0.2, 0.1, 0.0, 0.0, "none").is_err());
        for (t, c) in [(0.0, 0.0), (255.0, 0.0), (0.0, 255.0), (255.0, 255.0)] {
            assert!(PreparedChromaKeyWorkbook::new(green, 0.2, 0.1, t, c, "none").is_ok());
        }
        assert_eq!(
            workbook(green, 0.2, 0.1, -0.0, -0.0, "none").threshold_level().to_bits(),
            0
        );
        assert_eq!(
            workbook(green, 0.2, 0.1, 0.0, -0.0, "none").cutoff_level().to_bits(),
            0
        );
    }

    #[test]
    fn workbook_default_threshold_and_cutoff_equal_the_legacy_selection() {
        let legacy = PreparedChromaKey::new(Color::from_hex(0x00FF00), 0.2, 0.1).unwrap();
        let work = workbook(Color::from_hex(0x00FF00), 0.2, 0.1, 0.0, 0.0, "none");
        for rgb in [
            [0.0, 0.1, 0.0],
            [0.0, 2.0, 0.0],
            [2.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.1, 0.2, 0.3],
            [0.4, 0.6, 0.2],
            [1.0, 0.1, 0.2],
        ] {
            for alpha in [0.0_f32, 0.25, 1.0] {
                let rgba = [rgb[0], rgb[1], rgb[2], alpha];
                let expected = if alpha > 0.0 && alpha.is_finite() {
                    legacy.matte(rgb)
                } else {
                    0.0
                };
                assert_eq!(work.selection(rgba), expected, "{rgba:?}");
            }
        }
    }

    #[test]
    fn threshold_lifts_and_cutoff_darkens_retained_shadow_coverage() {
        let green = Color::from_hex(0x00FF00);
        let base = workbook(green, 0.2, 0.1, 0.0, 0.0, "none");
        let absorbed = [0.0, 1.0, 0.0, 1.0];
        let partial = [0.0, 0.8, 0.2, 1.0];
        assert_eq!(base.selection(absorbed), 1.0);
        let lifted = workbook(green, 0.2, 0.1, 127.5, 0.0, "none");
        assert_eq!(lifted.selection(absorbed), 0.5);
        assert!(lifted.selection(partial) <= base.selection(partial));
        // Threshold only raises a floor: very light non-key pixels remain 1
        // even at full threshold, while pure key retains its 255/255 shadow.
        let full = workbook(green, 0.2, 0.1, 255.0, 0.0, "none");
        assert_eq!(full.selection(absorbed), 0.0);
        assert_eq!(full.selection([1.0, 0.0, 0.0, 1.0]), 0.0);
        let cut = workbook(green, 0.2, 0.1, 0.0, 127.5, "none");
        assert_eq!(cut.selection(absorbed), 1.0);
        assert!(cut.selection(partial) >= base.selection(partial));
        let all_cut = workbook(green, 0.2, 0.1, 0.0, 255.0, "none");
        for rgba in [
            absorbed,
            partial,
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ] {
            assert_eq!(all_cut.selection(rgba), 1.0, "{rgba:?}");
        }
        // Going beyond the threshold floor removes that shadow floor.
        let past = workbook(green, 0.2, 0.1, 127.5, 255.0, "none");
        assert_eq!(past.selection(absorbed), 1.0);
        let darker = workbook(green, 0.2, 0.1, 127.5, 191.25, "none");
        assert_eq!(darker.selection(absorbed), 1.0);
    }

    #[test]
    fn workbook_zero_alpha_and_nonfinite_or_negative_inputs_never_get_selection() {
        let work = workbook(Color::from_hex(0x00FF00), 0.2, 0.1, 255.0, 0.0, "none");
        assert_eq!(work.selection([0.0, 1.0, 0.0, 0.0]), 0.0);
        assert_eq!(work.selection([0.0, 1.0, 0.0, -1.0]), 0.0);
        assert_eq!(work.selection([0.0, 1.0, 0.0, f32::NAN]), 0.0);
        assert_eq!(work.selection([f32::NAN, 1.0, 0.0, 1.0]), 0.0);
        assert_eq!(
            work.selection([-1.0, 1.0, 0.0, 1.0]),
            work.selection([0.0, 1.0, 0.0, 1.0])
        );
    }

    #[test]
    fn workbook_fingerprint_tracks_every_control_and_smoothing() {
        let green = Color::from_hex(0x00FF00);
        let base = workbook(green, 0.2, 0.1, 0.0, 0.0, "none");
        assert_eq!(base.semantic_fingerprint(), base.semantic_fingerprint());
        for variant in [
            workbook(Color::from_hex(0x00FF01), 0.2, 0.1, 0.0, 0.0, "none"),
            workbook(green, 0.21, 0.1, 0.0, 0.0, "none"),
            workbook(green, 0.2, 0.11, 0.0, 0.0, "none"),
            workbook(green, 0.2, 0.1, 1.0, 0.0, "none"),
            workbook(green, 0.2, 0.1, 0.0, 1.0, "none"),
            workbook(green, 0.2, 0.1, 0.0, 0.0, "low"),
            workbook(green, 0.2, 0.1, 0.0, 0.0, "high"),
        ] {
            assert_ne!(variant.semantic_fingerprint(), base.semantic_fingerprint());
        }
    }

    #[test]
    fn workbook_smoothing_radius_mapping_is_zero_one_two() {
        let green = Color::from_hex(0x00FF00);
        for (key, radius) in [("none", 0.0), ("low", 1.0), ("high", 2.0)] {
            let work = workbook(green, 0.2, 0.1, 0.0, 0.0, key);
            assert_eq!(work.smoothing().key(), key);
            assert_eq!(work.smoothing_feather_radius(), radius);
        }
    }
}
