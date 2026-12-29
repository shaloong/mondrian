//! Builtin Crop (TRF-02) zoom and edge-feather controls.
//!
//! The legacy four-inset hard crop stays on [`crate::EffectRenderOp::Crop`].
//! This module owns the controlled Float32 grade used only when the new
//! 缩放 zoom toggle or 羽化边缘 edge feather actually changes the result.
//!
//! The edge feather is an inward straight-alpha ramp measured in **output
//! pixels** (`0..=100`), not Vignette's normalized feather. It never blurs or
//! scales stored RGB. Zoom resamples the kept rectangle across the full frame
//! with premultiplied bilinear filtering so cropped-away pixels cannot bleed
//! into the result.

use std::hash::{Hash, Hasher};

use mondrian_core::{automation::PropertyValue, TimelineTime};

use crate::adjustment::EffectRasterRegion;
use crate::{EffectNode, EffectType};

/// Largest authored edge feather, in output pixels.
pub const CROP_AUTHOR_MAX_FEATHER_PIXELS: f32 = 100.0;

/// Rejected Crop authoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CropError {
    /// An inset was non-finite or outside `0..=1`.
    #[error("crop inset must be finite and within 0..=1")]
    Inset,
    /// The edge feather was non-finite or outside `0..=100` output pixels.
    #[error("crop edge feather must be finite and within 0..=100 output pixels")]
    Feather,
}

/// Resolved controls for one controlled builtin Crop.
///
/// Insets are source-relative fractions of the complete frame. `feather` is
/// the inward alpha feather width in output pixels. The legacy hard-crop path
/// is intentionally not represented here; the builder keeps emitting
/// [`crate::EffectRenderOp::Crop`] for that case.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropGrade {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    zoom: bool,
    feather: f32,
}

impl CropGrade {
    /// Validates one authored six-control Crop setup.
    ///
    /// Every number must be finite, every inset must lie in `0..=1`, and the
    /// output-pixel edge feather must lie in `0..=100`. Zero-width or
    /// zero-height kept rectangles (including inset sums at or above 100%)
    /// remain valid authoring: they simply produce transparent output.
    pub fn new(
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        zoom: bool,
        feather: f32,
    ) -> Result<Self, CropError> {
        for inset in [left, top, right, bottom] {
            if !inset.is_finite() || !(0.0..=1.0).contains(&inset) {
                return Err(CropError::Inset);
            }
        }
        if !feather.is_finite() || !(0.0..=CROP_AUTHOR_MAX_FEATHER_PIXELS).contains(&feather) {
            return Err(CropError::Feather);
        }
        Ok(Self { left, top, right, bottom, zoom, feather })
    }

    /// Left source-relative inset, `0..=1`.
    pub const fn left(self) -> f32 {
        self.left
    }

    /// Top source-relative inset, `0..=1`.
    pub const fn top(self) -> f32 {
        self.top
    }

    /// Right source-relative inset, `0..=1`.
    pub const fn right(self) -> f32 {
        self.right
    }

    /// Bottom source-relative inset, `0..=1`.
    pub const fn bottom(self) -> f32 {
        self.bottom
    }

    /// Whether the kept rectangle is stretched back across the full frame.
    pub const fn zoom(self) -> bool {
        self.zoom
    }

    /// Inward straight-alpha edge feather in output pixels, `0..=100`.
    pub const fn feather(self) -> f32 {
        self.feather
    }

    /// Alias for [`Self::feather`] naming the affected edge control.
    pub const fn edge_feather(self) -> f32 {
        self.feather
    }

    /// Normalized left/top inclusive and right/bottom exclusive edges.
    pub fn kept_rect(self) -> [f32; 4] {
        [self.left, self.top, 1. - self.right, 1. - self.bottom]
    }

    /// Freeze source bounds and inverse mapping on the actual stage grid.
    pub fn gpu_zoom_controls(self, width: u32, height: u32) -> [[f32; 4]; 2] {
        let b = CropBounds::from_grade(width, height, self);
        let [sx, sy] = b.zoom_scale(width, height);
        [
            [b.left, b.top, b.right, b.bottom],
            [sx, sy, self.feather, 0.],
        ]
    }

    /// Hashes every persisted control by its exact value bits.
    pub(crate) fn hash_controls(self, state: &mut impl Hasher) {
        self.left.to_bits().hash(state);
        self.top.to_bits().hash(state);
        self.right.to_bits().hash(state);
        self.bottom.to_bits().hash(state);
        self.zoom.hash(state);
        self.feather.to_bits().hash(state);
    }
}

/// Keeps the Crop authoring errors identifiable when the generic
/// property-schema gate rejects a tampered or reopened node first.
pub(crate) fn authored_validation_reason(effect: &EffectNode) -> Option<String> {
    let path = |parameter| EffectType::Crop.property_path(parameter);
    let left = match effect.evaluate_property(&path("left"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Some("crop left inset must be a number".to_owned()),
        None => 0.0,
    };
    let top = match effect.evaluate_property(&path("top"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Some("crop top inset must be a number".to_owned()),
        None => 0.0,
    };
    let right = match effect.evaluate_property(&path("right"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Some("crop right inset must be a number".to_owned()),
        None => 0.0,
    };
    let bottom = match effect.evaluate_property(&path("bottom"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Some("crop bottom inset must be a number".to_owned()),
        None => 0.0,
    };
    let zoom = match effect.evaluate_property(&path("zoom"), TimelineTime::ZERO) {
        Some(PropertyValue::Bool(value)) => value,
        Some(_) => return Some("crop zoom must be a boolean".to_owned()),
        None => false,
    };
    let feather = match effect.evaluate_property(&path("feather"), TimelineTime::ZERO) {
        Some(PropertyValue::Float(value)) => value,
        Some(_) => return Some("crop edge feather must be a number".to_owned()),
        None => 0.0,
    };
    CropGrade::new(left, top, right, bottom, zoom, feather)
        .err()
        .map(|error| error.to_string())
}

/// Complete-frame source-space kept rectangle, in pixel-center coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CropBounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl CropBounds {
    fn from_grade(frame_width: u32, frame_height: u32, grade: CropGrade) -> Self {
        let width = frame_width as f32;
        let height = frame_height as f32;
        let [left, top, right, bottom] = grade.kept_rect();
        Self {
            left: left * width,
            top: top * height,
            right: right * width,
            bottom: bottom * height,
        }
    }

    fn zoom_scale(self, width: u32, height: u32) -> [f32; 2] {
        [
            (self.right - self.left) / width.max(1) as f32,
            (self.bottom - self.top) / height.max(1) as f32,
        ]
    }

    fn contains_center(self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Smoothstep of normalized distance `d / f`, clamped to `[0, 1]`.
fn feather_factor(distance: f32, feather: f32) -> f32 {
    if feather > 0.0 {
        let u = (distance / feather).clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    } else {
        1.0
    }
}

/// Multiplies a straight alpha sample by its inward edge ramp, leaving RGB
/// untouched. A feather of zero is an exact identity on alpha.
fn apply_feather(pixel: &mut [f32; 4], distance: f32, feather: f32) {
    if feather > 0.0 {
        pixel[3] *= feather_factor(distance, feather);
    }
}

/// Premultiplied bilinear sample of the kept rectangle at source pixel-center
/// coordinates `(sx, sy)`. Neighbours whose centers fall outside the half-open
/// kept rectangle (or outside the frame) contribute transparent black.
///
/// The returned pixel is straight-alpha RGBA. An alpha of zero yields zero RGB.
fn sample_kept_premultiplied(
    pixels: &[[f32; 4]],
    frame_width: u32,
    frame_height: u32,
    bounds: CropBounds,
    sx: f32,
    sy: f32,
) -> [f32; 4] {
    let x = sx - 0.5;
    let y = sy - 0.5;
    let x0 = x.floor();
    let y0 = y.floor();
    let tx = x - x0;
    let ty = y - y0;
    let width = frame_width as usize;
    let mut premultiplied = [0.0_f32; 3];
    let mut alpha = 0.0_f32;
    for (offset_y, wy) in [(y0, 1.0 - ty), (y0 + 1.0, ty)] {
        for (offset_x, wx) in [(x0, 1.0 - tx), (x0 + 1.0, tx)] {
            let weight = wx * wy;
            if weight == 0.0 {
                continue;
            }
            let center_x = offset_x + 0.5;
            let center_y = offset_y + 0.5;
            if !bounds.contains_center(center_x, center_y) {
                continue;
            }
            if offset_x < 0.0
                || offset_y < 0.0
                || offset_x >= frame_width as f32
                || offset_y >= frame_height as f32
            {
                continue;
            }
            let index_x = offset_x as usize;
            let index_y = offset_y as usize;
            if index_x >= width || index_y >= frame_height as usize {
                continue;
            }
            let source = pixels[index_y * width + index_x];
            let contribution = weight * source[3];
            premultiplied[0] += contribution * source[0];
            premultiplied[1] += contribution * source[1];
            premultiplied[2] += contribution * source[2];
            alpha += contribution;
        }
    }
    if alpha == 0.0 {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        [
            premultiplied[0] / alpha,
            premultiplied[1] / alpha,
            premultiplied[2] / alpha,
            alpha,
        ]
    }
}

/// Executes the controlled Crop kernel over a complete-frame region.
///
/// Output pixel centers keep complete-frame coordinates (`region.x/y` plus
/// the local center). For `zoom == false` pixels inside the kept rectangle
/// copy their input straight RGBA, pixels outside become transparent black,
/// and a nonzero feather then multiplies only the copied alpha. For
/// `zoom == true` the full output frame is filled by a premultiplied bilinear
/// resample of the kept rectangle, followed by a feather measured from the
/// full output frame's edges.
///
/// Checkpoints are honored once before work and once per output row. An empty
/// kept rectangle yields transparent output. Zero dimensions and invalid
/// region geometry return without touching the input after the initial
/// checkpoint.
pub(crate) fn apply_crop_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    grade: CropGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    checkpoint()?;
    if !region.is_valid_for(pixels.len()) {
        return Ok(());
    }
    if region.width() == 0 || region.height() == 0 {
        return Ok(());
    }
    // Zoom samples arbitrary rows of the complete frame, so it is only
    // meaningful for a full-frame region; the execution requirements declare
    // that ROI for zoom grades and the dispatcher refuses partial regions.
    if grade.zoom && !region.is_full_frame() {
        return Ok(());
    }
    let frame_width = region.frame_width();
    let frame_height = region.frame_height();
    let bounds = CropBounds::from_grade(frame_width, frame_height, grade);
    let frame_width_f = frame_width as f32;
    let frame_height_f = frame_height as f32;
    let kept_width = bounds.right - bounds.left;
    let kept_height = bounds.bottom - bounds.top;
    // Precomputing the scale keeps an un-inset zoom (which maps every
    // pixel center onto itself) exactly on the integer-neighbor sample.
    let [zoom_x, zoom_y] = bounds.zoom_scale(frame_width, frame_height);
    let row_width = region.width() as usize;
    let region_x = region.x() as f32;
    let region_y = region.y() as f32;
    let mut output = vec![[0.0_f32; 4]; pixels.len()];
    for local_y in 0..region.height() as usize {
        checkpoint()?;
        let center_y = local_y as f32 + 0.5;
        let output_y = region_y + center_y;
        for local_x in 0..row_width {
            let center_x = local_x as f32 + 0.5;
            let output_x = region_x + center_x;
            let index = local_y * row_width + local_x;
            if !grade.zoom {
                if !bounds.contains_center(output_x, output_y) {
                    continue;
                }
                let mut pixel = pixels[index];
                if grade.feather > 0.0 {
                    let out_x = output_x - bounds.left;
                    let out_y = output_y - bounds.top;
                    let distance =
                        out_x.min(kept_width - out_x).min(out_y).min(kept_height - out_y);
                    apply_feather(&mut pixel, distance, grade.feather);
                }
                output[index] = pixel;
            } else {
                // Full-frame zoom: the output rectangle is the full W x H
                // frame and maps linearly onto the kept source rectangle.
                let sx = bounds.left + center_x * zoom_x;
                let sy = bounds.top + center_y * zoom_y;
                let mut pixel =
                    sample_kept_premultiplied(pixels, frame_width, frame_height, bounds, sx, sy);
                if grade.feather > 0.0 {
                    let distance = center_x
                        .min(frame_width_f - center_x)
                        .min(center_y)
                        .min(frame_height_f - center_y);
                    apply_feather(&mut pixel, distance, grade.feather);
                }
                output[index] = pixel;
            }
        }
    }
    pixels.copy_from_slice(&output);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::convert::Infallible;
    use std::hash::Hasher;

    use super::*;
    use crate::adjustment::EffectRasterRegion;

    fn grade(left: f32, top: f32, right: f32, bottom: f32, zoom: bool, feather: f32) -> CropGrade {
        CropGrade::new(left, top, right, bottom, zoom, feather).expect("valid CropGrade")
    }

    fn apply(pixels: &mut [[f32; 4]], region: EffectRasterRegion, grade: CropGrade) {
        apply_crop_f32_controlled(pixels, region, grade, &mut || Ok::<(), Infallible>(()))
            .expect("Crop kernel cannot fail with an infallible checkpoint");
    }

    fn pixels_of(
        width: u32,
        height: u32,
        mut pixel: impl FnMut(u32, u32) -> [f32; 4],
    ) -> Vec<[f32; 4]> {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push(pixel(x, y));
            }
        }
        pixels
    }

    fn assert_close(actual: [f32; 4], expected: [f32; 4], what: &str) {
        for channel in 0..4 {
            assert!(
                (actual[channel] - expected[channel]).abs() <= 1.0e-6,
                "{what}: channel {channel}: actual {actual:?}, expected {expected:?}"
            );
        }
    }

    fn assert_feathered(actual: [f32; 4], source: [f32; 4], ramp: f32, what: &str) {
        if ramp == 0.0 {
            assert_eq!(
                actual, [0.0; 4],
                "{what}: outside the kept rectangle or fully feathered"
            );
        } else {
            assert_eq!(
                &actual[..3],
                &source[..3],
                "{what}: stored RGB must stay unchanged"
            );
            let expected_alpha = source[3] * ramp;
            assert!(
                (actual[3] - expected_alpha).abs() <= 1.0e-6,
                "{what}: alpha {} != {expected_alpha}",
                actual[3]
            );
        }
    }

    fn control_hash(grade: CropGrade) -> u64 {
        let mut hasher = DefaultHasher::new();
        grade.hash_controls(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn crop_grade_validates_every_control_and_hashes_exact_bits() {
        for invalid_inset in [
            -0.001_f32,
            1.001,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            for position in 0..4 {
                let mut insets = [0.125_f32; 4];
                insets[position] = invalid_inset;
                assert_eq!(
                    CropGrade::new(insets[0], insets[1], insets[2], insets[3], false, 0.0),
                    Err(CropError::Inset),
                    "inset position {position} accepted {invalid_inset}"
                );
            }
        }
        for invalid_feather in [
            -0.01_f32,
            100.001,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            assert_eq!(
                CropGrade::new(0.0, 0.0, 0.0, 0.0, true, invalid_feather),
                Err(CropError::Feather),
                "feather accepted {invalid_feather}"
            );
        }
        for boundary in [0.0_f32, 1.0] {
            for position in 0..4 {
                let mut insets = [0.125_f32; 4];
                insets[position] = boundary;
                assert!(
                    CropGrade::new(insets[0], insets[1], insets[2], insets[3], false, 0.0).is_ok()
                );
            }
        }
        for boundary in [0.0_f32, 100.0] {
            assert!(CropGrade::new(0.0, 0.0, 0.0, 0.0, false, boundary).is_ok());
        }

        let valid = grade(0.125, 0.25, 0.0625, 0.5, true, 1.5);
        assert_eq!(valid.left(), 0.125);
        assert_eq!(valid.top(), 0.25);
        assert_eq!(valid.right(), 0.0625);
        assert_eq!(valid.bottom(), 0.5);
        assert!(valid.zoom());
        assert_eq!(valid.feather(), 1.5);
        assert_eq!(valid.edge_feather(), 1.5);
        // Inset sums at or beyond 100% are valid authoring and yield an empty
        // kept rectangle, which the kernel renders transparently.
        assert!(CropGrade::new(0.75, 0.0, 0.75, 0.0, true, 5.0).is_ok());

        let base = control_hash(valid);
        for other in [
            grade(0.25, 0.25, 0.0625, 0.5, true, 1.5),
            grade(0.125, 0.125, 0.0625, 0.5, true, 1.5),
            grade(0.125, 0.25, 0.125, 0.5, true, 1.5),
            grade(0.125, 0.25, 0.0625, 0.25, true, 1.5),
            grade(0.125, 0.25, 0.0625, 0.5, false, 1.5),
            grade(0.125, 0.25, 0.0625, 0.5, true, 1.25),
        ] {
            assert_ne!(
                base,
                control_hash(other),
                "a changed control shared a cache hash"
            );
        }
        let zero = grade(0.0, 0.0, 0.0, 0.0, false, 0.0);
        let negative_zero = grade(-0.0, 0.0, 0.0, 0.0, false, 0.0);
        assert_ne!(control_hash(zero), control_hash(negative_zero));
        assert_eq!(base, control_hash(valid));
    }

    #[test]
    fn crop_without_zoom_or_feather_is_the_hard_inset_crop() {
        let cases: [(u32, u32, [f32; 4]); 6] = [
            (4, 4, [0.25, 0.25, 0.25, 0.25]),
            (5, 3, [0.2, 0.1, 0.4, 0.3]),
            (7, 4, [0.0, 0.0, 0.0, 0.0]),
            (4, 2, [0.5, 0.0, 0.5, 0.0]),
            (3, 3, [0.4, 0.4, 0.4, 0.4]),
            (4, 2, [0.6, 0.0, 0.6, 0.0]),
        ];
        for (width, height, [left, top, right, bottom]) in cases {
            let grade = grade(left, top, right, bottom, false, 0.0);
            let source = pixels_of(width, height, |x, y| {
                [x as f32 + 0.25, y as f32 + 0.5, 0.75, 0.6]
            });
            let mut actual = source.clone();
            apply(
                &mut actual,
                EffectRasterRegion::full_frame(width, height),
                grade,
            );
            let bounds = CropBounds::from_grade(width, height, grade);
            for y in 0..height {
                for x in 0..width {
                    let index = (y * width + x) as usize;
                    let expected = if bounds.contains_center(x as f32 + 0.5, y as f32 + 0.5) {
                        source[index]
                    } else {
                        [0.0; 4]
                    };
                    assert_eq!(
                        actual[index], expected,
                        "pixel ({x}, {y}) of {width}x{height}"
                    );
                }
            }
        }
    }

    #[test]
    fn crop_feather_ramps_from_the_result_rect_edges_with_smoothstep() {
        let source = pixels_of(8, 8, |x, y| {
            [
                0.1 + 0.03 * x as f32,
                0.2 + 0.04 * y as f32,
                0.65 - 0.01 * x as f32,
                0.8 - 0.01 * x as f32,
            ]
        });
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(8, 8),
            grade(0.125, 0.125, 0.125, 0.125, false, 2.0),
        );
        let ramps: [[f32; 8]; 8] = [
            [0.0; 8],
            [
                0.0, 0.15625, 0.15625, 0.15625, 0.15625, 0.15625, 0.15625, 0.0,
            ],
            [
                0.0, 0.15625, 0.84375, 0.84375, 0.84375, 0.84375, 0.15625, 0.0,
            ],
            [0.0, 0.15625, 0.84375, 1.0, 1.0, 0.84375, 0.15625, 0.0],
            [0.0, 0.15625, 0.84375, 1.0, 1.0, 0.84375, 0.15625, 0.0],
            [
                0.0, 0.15625, 0.84375, 0.84375, 0.84375, 0.84375, 0.15625, 0.0,
            ],
            [
                0.0, 0.15625, 0.15625, 0.15625, 0.15625, 0.15625, 0.15625, 0.0,
            ],
            [0.0; 8],
        ];
        for (y, row) in ramps.iter().enumerate() {
            for (x, &ramp) in row.iter().enumerate() {
                let index = y * 8 + x;
                assert_feathered(
                    actual[index],
                    source[index],
                    ramp,
                    &format!("pixel ({x}, {y})"),
                );
            }
        }
    }

    #[test]
    fn crop_feather_on_a_partial_region_uses_result_coordinates_not_frame_coordinates() {
        // Frame 16x8 with 25% left/right crop keeps [4,12) x [0,8). The region
        // starts one column before the kept rectangle, so its local-to-result
        // offset must be honoured when measuring the feather distance.
        let region = EffectRasterRegion::new(16, 8, 3, 0, 10, 8);
        let source = pixels_of(10, 8, |x, y| {
            [0.05 * x as f32 + 0.01, 0.05 * y as f32 + 0.02, 0.3, 0.8]
        });
        let mut actual = source.clone();
        apply(&mut actual, region, grade(0.25, 0.0, 0.25, 0.0, false, 2.0));
        for y in 0..8_u32 {
            for local_x in 0..10_u32 {
                let ramp = if (1..=8).contains(&local_x) {
                    let column = (local_x - 1) as usize;
                    match y {
                        0 | 7 => [0.15625; 8][column],
                        1 | 6 => [
                            0.15625, 0.84375, 0.84375, 0.84375, 0.84375, 0.84375, 0.84375, 0.15625,
                        ][column],
                        _ => [0.15625, 0.84375, 1.0, 1.0, 1.0, 1.0, 0.84375, 0.15625][column],
                    }
                } else {
                    0.0
                };
                let index = (y * 10 + local_x) as usize;
                assert_feathered(
                    actual[index],
                    source[index],
                    ramp,
                    &format!("local pixel ({local_x}, {y})"),
                );
            }
        }
    }

    #[test]
    fn crop_zoom_maps_the_kept_rectangle_horizontally_with_premultiplied_bilinear() {
        let source = vec![
            [1.0, 0.0, 0.0, 1.0],
            [0.9, 0.1, 0.2, 1.0],
            [0.2, 0.3, 0.9, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.5, 0.5, 0.5, 0.4],
            [0.8, 0.4, 0.2, 0.5],
            [0.2, 0.3, 0.4, 0.25],
            [0.1, 0.2, 0.3, 0.6],
        ];
        let expected = [
            [0.9, 0.1, 0.2, 0.75],
            [0.725, 0.15, 0.375, 1.0],
            [0.375, 0.25, 0.725, 1.0],
            [0.2, 0.3, 0.9, 0.75],
            [0.8, 0.4, 0.2, 0.375],
            [5.0 / 7.0, 27.0 / 70.0, 8.0 / 35.0, 0.4375],
            [0.44, 0.34, 0.32, 0.3125],
            [0.2, 0.3, 0.4, 0.1875],
        ];
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(4, 2),
            grade(0.25, 0.0, 0.25, 0.0, true, 0.0),
        );
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert_close(*actual, expected, &format!("zoom pixel {index}"));
        }
    }

    #[test]
    fn crop_zoom_maps_the_kept_rectangle_vertically_and_discards_outside_rows() {
        let source = vec![
            [1.0, 0.0, 0.0, 1.0],
            [0.8, 0.4, 0.2, 0.5],
            [0.2, 0.3, 0.4, 0.25],
            [0.0, 0.0, 1.0, 1.0],
        ];
        let expected = [
            [0.8, 0.4, 0.2, 0.375],
            [5.0 / 7.0, 27.0 / 70.0, 8.0 / 35.0, 0.4375],
            [0.44, 0.34, 0.32, 0.3125],
            [0.2, 0.3, 0.4, 0.1875],
        ];
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(1, 4),
            grade(0.0, 0.25, 0.0, 0.25, true, 0.0),
        );
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert_close(*actual, expected, &format!("vertical zoom pixel {index}"));
        }
    }

    #[test]
    fn crop_zoom_without_insets_stays_within_resampling_roundoff_of_the_original() {
        let source = pixels_of(5, 3, |x, y| {
            [
                0.1 + 0.11 * x as f32,
                0.2 + 0.07 * y as f32,
                0.9 - 0.05 * x as f32,
                0.35 + 0.1 * x as f32 - 0.03 * y as f32,
            ]
        });
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(5, 3),
            grade(0.0, 0.0, 0.0, 0.0, true, 0.0),
        );
        for (index, (actual, source)) in actual.iter().zip(&source).enumerate() {
            assert_close(*actual, *source, &format!("un-inset zoom pixel {index}"));
        }
    }

    #[test]
    fn crop_feather_wider_than_the_result_reaches_every_pixel_without_reversing() {
        let source = pixels_of(4, 4, |x, y| [0.1 * x as f32, 0.2 * y as f32, 0.4, 1.0]);
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(4, 4),
            grade(0.0, 0.0, 0.0, 0.0, false, 10.0),
        );
        for (index, pixel) in actual.iter().enumerate() {
            let x = (index % 4) as f32;
            let y = (index / 4) as f32;
            let inward = (x + 0.5).min(3.5 - x).min(y + 0.5).min(3.5 - y);
            // feather=10 > the 4x4 result: border centers sit at 0.5 px,
            // the middle four at 1.5 px. Both ramps are positive and the
            // interior is strictly less feathered than every border pixel.
            let expected_alpha = if inward < 1.0 { 0.00725 } else { 0.06075 };
            assert!(pixel[3] > 0.0 && pixel[3] < 1.0);
            assert!(
                (pixel[3] - expected_alpha).abs() <= 1.0e-6,
                "pixel {index}: {}",
                pixel[3]
            );
        }
        assert!(
            actual[5][3] > actual[0][3],
            "the feather ramp must not reverse"
        );
    }

    #[test]
    fn crop_zoom_and_feather_compose_on_the_full_output_frame() {
        let source = pixels_of(4, 4, |x, y| {
            [
                0.08 * x as f32 + 0.1,
                0.07 * y as f32 + 0.2,
                0.55,
                0.6 + 0.05 * x as f32 + 0.03 * y as f32,
            ]
        });
        let region = EffectRasterRegion::full_frame(4, 4);
        let mut zoom_only = source.clone();
        apply(
            &mut zoom_only,
            region,
            grade(0.25, 0.25, 0.25, 0.25, true, 0.0),
        );
        let mut combined = source.clone();
        apply(
            &mut combined,
            region,
            grade(0.25, 0.25, 0.25, 0.25, true, 2.0),
        );
        for (index, (combined, zoom_only)) in combined.iter().zip(&zoom_only).enumerate() {
            let x = index % 4;
            let y = index / 4;
            let ramp = if (1..=2).contains(&x) && (1..=2).contains(&y) {
                0.84375
            } else {
                0.15625
            };
            assert_eq!(
                &combined[..3],
                &zoom_only[..3],
                "pixel {index}: feather changed RGB"
            );
            assert!(
                (combined[3] - zoom_only[3] * ramp).abs() <= 1.0e-6,
                "pixel {index}: {} != {} * {ramp}",
                combined[3],
                zoom_only[3]
            );
            assert!(
                zoom_only[3] > 0.0,
                "the zoom test must retain coverage at pixel {index}"
            );
        }
    }

    #[test]
    fn crop_zoom_with_zero_alpha_coverage_stays_transparent_black() {
        let source = pixels_of(2, 2, |x, y| {
            [0.9, 0.4 + 0.1 * y as f32, 0.1 * x as f32, 0.0]
        });
        let mut actual = source.clone();
        apply(
            &mut actual,
            EffectRasterRegion::full_frame(2, 2),
            grade(0.0, 0.0, 0.0, 0.0, true, 1.0),
        );
        assert!(
            actual.iter().all(|pixel| *pixel == [0.0; 4]),
            "zero alpha leaked RGB: {actual:?}"
        );
    }

    #[test]
    fn crop_zoom_with_an_empty_kept_rectangle_is_transparent() {
        for (left, right) in [(0.5_f32, 0.5_f32), (0.6, 0.6), (0.25, 0.75)] {
            let source = pixels_of(4, 3, |x, y| [0.2 * x as f32, 0.3 * y as f32, 0.4, 0.9]);
            let mut actual = source.clone();
            apply(
                &mut actual,
                EffectRasterRegion::full_frame(4, 3),
                grade(left, 0.0, right, 0.0, true, 4.0),
            );
            assert!(
                actual.iter().all(|pixel| *pixel == [0.0; 4]),
                "{left}/{right} did not clear"
            );
        }
    }

    #[test]
    fn crop_controlled_handles_zero_dimensions_and_honours_row_checkpoints() {
        let mut empty: Vec<[f32; 4]> = Vec::new();
        apply(
            &mut empty,
            EffectRasterRegion::full_frame(0, 0),
            grade(0.0, 0.0, 0.0, 0.0, true, 10.0),
        );
        apply(
            &mut empty,
            EffectRasterRegion::new(4, 4, 0, 0, 0, 3),
            grade(0.25, 0.25, 0.25, 0.25, false, 2.0),
        );
        assert!(empty.is_empty());

        let source = pixels_of(6, 4, |x, y| [0.1 * x as f32, 0.2 * y as f32, 0.3, 0.9]);
        for grade in [
            grade(0.25, 0.25, 0.25, 0.25, false, 2.0),
            grade(0.25, 0.25, 0.25, 0.25, true, 2.0),
        ] {
            let region = EffectRasterRegion::full_frame(6, 4);
            let mut pixels = source.clone();
            let mut calls = 0_usize;
            let result = apply_crop_f32_controlled(&mut pixels, region, grade, &mut || {
                calls += 1;
                if calls == 3 {
                    Err("stop")
                } else {
                    Ok(())
                }
            });
            assert_eq!(result, Err("stop"));
            assert_eq!(calls, 3);
            assert_eq!(
                pixels, source,
                "a cancelled row must leave the buffer untouched"
            );

            let mut pixels = source.clone();
            let mut calls = 0_usize;
            apply_crop_f32_controlled(&mut pixels, region, grade, &mut || {
                calls += 1;
                Ok::<(), Infallible>(())
            })
            .expect("infallible checkpoint");
            assert_eq!(
                calls,
                1 + 4,
                "one initial checkpoint plus one per output row"
            );
        }
    }
}
