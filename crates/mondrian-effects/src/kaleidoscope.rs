//! Kaleidoscope: folds the frame into radial wedges around an authored centre.
//!
//! The destination angle is reduced to one wedge of `2π / mirroring` radians
//! and alternate wedges are mirrored, which produces the classic symmetric
//! pattern. `size` magnifies the sampled radius (a value of 200 % shows twice
//! as much of the frame), `rotation` turns the whole fold and `floating
//! centre` reads the authored centre as a fraction of the frame instead of
//! absolute pixels.
//!
//! Sampling is nearest-neighbour with a clamped source coordinate: the fold
//! is a pure coordinate remap, so the result is deterministic and cheap, and
//! pixels outside the frame replicate the edge instead of inventing colour.

use thiserror::Error;

/// Smallest accepted kaleidoscope size as a percentage.
pub const KALEIDOSCOPE_MIN_SIZE: f32 = 1.0;
/// Largest accepted kaleidoscope size as a percentage.
pub const KALEIDOSCOPE_MAX_SIZE: f32 = 1_000.0;
/// Smallest accepted wedge count.
pub const KALEIDOSCOPE_MIN_MIRRORING: u32 = 1;
/// Largest accepted wedge count.
pub const KALEIDOSCOPE_MAX_MIRRORING: u32 = 9;

#[derive(Debug, Error, PartialEq)]
pub enum KaleidoscopeError {
    #[error("kaleidoscope centre must be finite")]
    Center,
    #[error("kaleidoscope size must be finite and within [{KALEIDOSCOPE_MIN_SIZE}, {KALEIDOSCOPE_MAX_SIZE}] percent")]
    Size,
    #[error("kaleidoscope mirroring must be within [{KALEIDOSCOPE_MIN_MIRRORING}, {KALEIDOSCOPE_MAX_MIRRORING}]")]
    Mirroring,
    #[error("kaleidoscope rotation must be finite")]
    Rotation,
    #[error("kaleidoscope floating centre must be finite and within [0, 1]")]
    FloatingCenter,
}

/// Authored kaleidoscope parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KaleidoscopeGrade {
    center: [f32; 2],
    size_percent: f32,
    mirroring: u32,
    rotation_degrees: f32,
    floating_center: bool,
}

impl KaleidoscopeGrade {
    /// Validate the center, tile size, symmetry, rotation and center behavior.
    pub fn new(
        center: [f32; 2],
        size_percent: f32,
        mirroring: u32,
        rotation_degrees: f32,
        floating_center: bool,
    ) -> Result<Self, KaleidoscopeError> {
        if !center[0].is_finite() || !center[1].is_finite() {
            return Err(KaleidoscopeError::Center);
        }
        if !size_percent.is_finite()
            || !(KALEIDOSCOPE_MIN_SIZE..=KALEIDOSCOPE_MAX_SIZE).contains(&size_percent)
        {
            return Err(KaleidoscopeError::Size);
        }
        if !(KALEIDOSCOPE_MIN_MIRRORING..=KALEIDOSCOPE_MAX_MIRRORING).contains(&mirroring) {
            return Err(KaleidoscopeError::Mirroring);
        }
        if !rotation_degrees.is_finite() {
            return Err(KaleidoscopeError::Rotation);
        }
        Ok(Self {
            center,
            size_percent,
            mirroring,
            rotation_degrees,
            floating_center,
        })
    }

    /// Centre in absolute pixels, or in fractions of the frame when the
    /// floating flag is set.
    pub fn center(&self) -> [f32; 2] {
        self.center
    }

    /// Authored tile size as a percentage.
    pub fn size_percent(&self) -> f32 {
        self.size_percent
    }

    /// Index of the selected reflection pattern.
    pub fn mirroring(&self) -> u32 {
        self.mirroring
    }

    /// Rotation of the pattern in degrees.
    pub fn rotation_degrees(&self) -> f32 {
        self.rotation_degrees
    }

    /// Whether the pattern uses a floating center.
    pub fn floating_center(&self) -> bool {
        self.floating_center
    }

    /// One wedge spans `2π / mirroring`; a single wedge with no rotation and
    /// a full-size window is the only configuration that leaves the frame
    /// alone, and even then only around the centre.
    pub const fn is_identity(&self) -> bool {
        self.mirroring == 1
            && self.rotation_degrees == 0.0
            && (self.size_percent - 100.0).abs() <= f32::EPSILON
            && self.center[0] == 0.0
            && self.center[1] == 0.0
            && !self.floating_center
    }

    fn projection(self, width: u32, height: u32) -> Projection {
        let mut center = self.center.map(f64::from);
        if self.floating_center {
            center[0] *= f64::from(width);
            center[1] *= f64::from(height);
        }
        Projection {
            center,
            scale: f64::from(self.size_percent) / 100.,
            rotation: f64::from(self.rotation_degrees).rem_euclid(360.).to_radians(),
            wedge: std::f64::consts::TAU / f64::from(self.mirroring),
        }
    }

    /// Resolve one nearest texel, including edge replication.
    pub fn source_pixel(&self, x: u32, y: u32, width: u32, height: u32) -> (usize, usize) {
        let (w, h) = (width.max(1), height.max(1));
        let x = x.min(w - 1);
        let projection = self.projection(w, h);
        let mut start = 0;
        for span in projection.row(y.min(h - 1), w) {
            if x < span.end {
                return span.texel(x - start, w, h);
            }
            start = span.end;
        }
        unreachable!("a nonempty row always ends at its width")
    }

    /// Storage payload for six fixed-stride affine spans per row.
    pub const fn gpu_upload_bytes(height: u32) -> u64 {
        height as u64 * ROW_WORDS as u64 * 4
    }

    /// Pack exclusive span ends and two Q24.40 ramps per span. The shader
    /// multiplies fractional steps by a 16-bit offset using two 16-bit limbs.
    pub fn gpu_words(self, width: u32, height: u32) -> Option<Vec<u32>> {
        if width == 0 || height == 0 || width > u16::MAX.into() || height > u16::MAX.into() {
            return None;
        }
        let projection = self.projection(width, height);
        let mut words = vec![0; height as usize * ROW_WORDS];
        for (y, row) in words.chunks_exact_mut(ROW_WORDS).enumerate() {
            let mut slots = row.chunks_exact_mut(SPAN_WORDS);
            for span in projection.row(y as u32, width) {
                let slot = slots.next()?;
                slot[0] = span.end;
                span.x.pack(&mut slot[1..5]);
                span.y.pack(&mut slot[5..9]);
            }
        }
        Some(words)
    }
}

// A horizontal line sweeps at most half a turn, crossing at most five of
// the nine possible rays. Even the centre row has a monotone angle.
const SPAN_WORDS: usize = 9;
const ROW_WORDS: usize = 6 * SPAN_WORDS;
const UNIT: f64 = (1_u64 << 40) as f64;
// Half a quantisation unit per step across the largest admitted 8192px row.
// This keeps exact integer boundaries from rounding into the preceding texel.
const SEAM_BIAS: i128 = 4096;

struct Ramp {
    origin: i128,
    step: i64,
}

impl Ramp {
    fn new(origin: f64, step: f64) -> Self {
        // Leave headroom even for finite centres far outside the canvas.
        // No legal step (<= 10 px) can bring a clamped origin back into view.
        Self {
            origin: (origin.clamp(-1e12, 1e12) * UNIT).round() as i128 + SEAM_BIAS,
            step: (step * UNIT).round() as i64,
        }
    }

    fn texel(&self, offset: u32, length: u32) -> usize {
        let value = self.origin + i128::from(self.step) * i128::from(offset);
        (value >> 40).clamp(0, i128::from(length - 1)) as usize
    }

    fn pack(&self, words: &mut [u32]) {
        // Keep at least 2^21 pixels of headroom for signed GPU arithmetic.
        let bound = 1_i128 << 61;
        let base = self.origin.clamp(-bound, bound) as i64;
        words.copy_from_slice(&[
            base as u32,
            (base >> 32) as u32,
            self.step as u32,
            (self.step >> 32) as u32,
        ]);
    }
}

struct Span {
    end: u32,
    x: Ramp,
    y: Ramp,
}

impl Span {
    fn texel(&self, offset: u32, width: u32, height: u32) -> (usize, usize) {
        (self.x.texel(offset, width), self.y.texel(offset, height))
    }
}

struct Projection {
    center: [f64; 2],
    scale: f64,
    rotation: f64,
    wedge: f64,
}

impl Projection {
    fn row(&self, y: u32, width: u32) -> impl Iterator<Item = Span> + '_ {
        let [cx, cy] = self.center;
        let py = f64::from(y) + 0.5;
        let dy = py - cy;
        let sector = move |x: u32| {
            ((dy.atan2(f64::from(x) + 0.5 - cx) - self.rotation) / self.wedge).floor() as i32
        };
        let last = sector(width - 1);
        let mut start = 0;
        std::iter::from_fn(move || {
            if start == width {
                return None;
            }
            let index = sector(start);
            let mut end = width;
            if index != last {
                let mut low = start + 1;
                while low < end {
                    let mid = low + (end - low) / 2;
                    if sector(mid) == index {
                        low = mid + 1;
                    } else {
                        end = mid;
                    }
                }
            }
            // Preserve signed sector parity across the atan2 branch cut,
            // including odd wedge counts. Reflection reverses the local Y axis.
            let odd = index.rem_euclid(2);
            let angle = self.rotation + f64::from(index + odd) * self.wedge;
            let (sin, cos) = angle.sin_cos();
            let a = self.scale * cos;
            let b = self.scale * sin;
            let sign = if odd == 0 { 1. } else { -1. };
            let px = f64::from(start) + 0.5;
            // Group centre terms so a unit transform retains the subpixel
            // position even if the centre is far beyond the raster.
            let sx = (1. - a) * cx - b * cy + a * px + b * py;
            let sy = (1. - sign * a) * cy + sign * b * cx + sign * (a * py - b * px);
            start = end;
            Some(Span {
                end,
                x: Ramp::new(sx, a),
                y: Ramp::new(sy, -sign * b),
            })
        })
    }
}

/// Applies the kaleidoscope in place from a snapshot of the source frame.
pub(crate) fn apply_kaleidoscope_f32_controlled<E>(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &KaleidoscopeGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) {
        return Ok(false);
    }
    let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
        return Ok(false);
    };
    checkpoint()?;
    if grade.is_identity() {
        return Ok(true);
    }
    const INTERVAL: usize = 65_536;
    let mut source = Vec::with_capacity(pixels.len());
    for chunk in pixels.chunks(INTERVAL) {
        source.extend_from_slice(chunk);
        checkpoint()?;
    }
    let projection = grade.projection(w, h);
    let mut written = 0;
    for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
        let mut start = 0;
        for span in projection.row(y as u32, w) {
            for (offset, pixel) in row[start..span.end as usize].iter_mut().enumerate() {
                let (sx, sy) = span.texel(offset as u32, w, h);
                *pixel = source[sy * width + sx];
                written += 1;
                if written == INTERVAL {
                    checkpoint()?;
                    written = 0;
                }
            }
            start = span.end as usize;
        }
    }
    checkpoint()?;
    Ok(true)
}

/// Whole-frame helper shared by tests and the renderer parity check.
pub fn kaleidoscope_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: &KaleidoscopeGrade,
) -> bool {
    match apply_kaleidoscope_f32_controlled(pixels, width, height, grade, &mut || {
        Ok::<(), std::convert::Infallible>(())
    }) {
        Ok(applied) => applied,
        Err(never) => match never {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(mirroring: u32, size: f32, rotation: f32) -> KaleidoscopeGrade {
        KaleidoscopeGrade::new([2.0, 2.0], size, mirroring, rotation, false).expect("valid grade")
    }

    fn ramp(width: usize, height: usize) -> Vec<[f32; 4]> {
        (0..width * height).map(|index| [index as f32, 0.0, 0.0, 1.0]).collect()
    }

    #[test]
    fn range_validation_rejects_impossible_parameters() {
        assert_eq!(
            KaleidoscopeGrade::new([0.0, 0.0], 0.0, 3, 0.0, false).unwrap_err(),
            KaleidoscopeError::Size
        );
        assert_eq!(
            KaleidoscopeGrade::new([0.0, 0.0], 100.0, 10, 0.0, false).unwrap_err(),
            KaleidoscopeError::Mirroring
        );
        assert_eq!(
            KaleidoscopeGrade::new([f32::NAN, 0.0], 100.0, 3, 0.0, false).unwrap_err(),
            KaleidoscopeError::Center
        );
    }

    #[test]
    fn single_wedge_at_the_origin_maps_the_frame_onto_itself() {
        let grade = KaleidoscopeGrade::new([0.0, 0.0], 100.0, 1, 0.0, false).expect("identity");
        let mut frame = ramp(2, 2);
        let original = frame.clone();
        assert!(kaleidoscope_frame_f32(&mut frame, 2, 2, &grade));
        assert_eq!(frame, original);
        assert!(grade.is_identity());
    }

    #[test]
    fn mirrors_produce_symmetric_samples() {
        let grade = grade(2, 100.0, 0.0);
        // With two wedges the fold line runs along the horizontal axis through
        // the centre, so pixel rows that mirror across that line (pixel centres
        // at -0.5 and +0.5 around centre y = 2.0) share one source pixel.
        assert_eq!(
            grade.source_pixel(0, 1, 4, 4),
            grade.source_pixel(0, 2, 4, 4)
        );
        assert_eq!(
            grade.source_pixel(3, 1, 4, 4),
            grade.source_pixel(3, 2, 4, 4)
        );
    }

    #[test]
    fn size_scales_the_sampled_radius() {
        let small = grade(1, 50.0, 0.0);
        let large = grade(1, 200.0, 0.0);
        let (near_x, _) = small.source_pixel(3, 2, 4, 4);
        let (far_x, _) = large.source_pixel(3, 2, 4, 4);
        assert!(far_x >= near_x);
    }

    #[test]
    fn floats_the_centre_when_asked() {
        let absolute = KaleidoscopeGrade::new([8.0, 8.0], 100.0, 1, 0.0, false).unwrap();
        let floating = KaleidoscopeGrade::new([0.5, 0.5], 100.0, 1, 0.0, true).unwrap();
        // A floating centre of 0.5 sits at the middle of an 16x16 frame.
        assert_eq!(
            floating.source_pixel(8, 8, 16, 16),
            absolute.source_pixel(8, 8, 16, 16)
        );
    }

    #[test]
    fn transparent_pixels_and_extended_ranges_survive() {
        let grade = KaleidoscopeGrade::new([0.0, 0.0], 100.0, 1, 0.0, false).unwrap();
        let mut frame: Vec<[f32; 4]> = vec![[0.0, 0.0, 0.0, 0.0], [2.5, -0.5, 1.0, 1.0]];
        assert!(kaleidoscope_frame_f32(&mut frame, 2, 1, &grade));
        assert_eq!(frame, vec![[0.0, 0.0, 0.0, 0.0], [2.5, -0.5, 1.0, 1.0]]);
    }

    #[test]
    fn mismatched_frame_size_is_rejected() {
        let grade = grade(4, 100.0, 0.0);
        let mut frame = ramp(2, 2);
        assert!(!kaleidoscope_frame_f32(&mut frame, 3, 2, &grade));
    }

    #[test]
    fn spans_match_an_independent_polar_reference_on_both_sides_of_the_cut() {
        let (w, h) = (123, 31);
        let original = ramp(w, h);
        for count in 1..=9 {
            for rotation in [0., 90., -12.5, 207.75, -450., 35., 180., 359.9] {
                for size in [1., 20., 100., 1000.] {
                    let grade =
                        KaleidoscopeGrade::new([62., 15.5], size, count, rotation, false).unwrap();
                    let mut result = original.clone();
                    assert!(kaleidoscope_frame_f32(&mut result, w, h, &grade));
                    let packet = grade.gpu_words(w as u32, h as u32).unwrap();
                    assert_eq!(
                        packet.len() * 4,
                        KaleidoscopeGrade::gpu_upload_bytes(h as u32) as usize
                    );
                    let wedge = std::f64::consts::TAU / f64::from(count);
                    let r = f64::from(rotation).rem_euclid(360.).to_radians();
                    for (i, out) in result.iter().enumerate() {
                        let dx = (i % w) as f64 + 0.5 - 62.;
                        let dy = (i / w) as f64 + 0.5 - 15.5;
                        let angle = dy.atan2(dx) - r;
                        let segment = (angle / wedge).floor();
                        let mut local = angle - segment * wedge;
                        if (segment as i32).rem_euclid(2) == 1 {
                            local = wedge - local;
                        }
                        let radius = dx.hypot(dy) * f64::from(size) / 100.;
                        let texel = |value: f64, length: usize| {
                            let snapped = if (value.round() - value).abs() < 1e-9 {
                                value.round()
                            } else {
                                value
                            };
                            (snapped.floor() as usize).min(length - 1)
                        };
                        let sx = texel(62. + radius * local.cos(), w);
                        let sy = texel(15.5 + radius * local.sin(), h);
                        assert_eq!(*out, original[sy * w + sx], "{grade:?}, pixel {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn extreme_centres_and_wide_rows_are_bounded_and_cancellable() {
        let remote = KaleidoscopeGrade::new([f32::MAX, -f32::MAX], 1000., 9, -270., true).unwrap();
        assert!(remote.gpu_words(0, 1).is_none());
        assert!(remote.gpu_words(65536, 1).is_none());
        assert!(remote.gpu_words(8192, 1).is_some());
        let mut row = ramp(131_072, 1);
        let mut calls = 0;
        let result = apply_kaleidoscope_f32_controlled(&mut row, 131_072, 1, &remote, &mut || {
            calls += 1;
            if calls == 4 {
                Err("cancel")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancel"));
        let (x, y) = remote.source_pixel(131_071, 0, 131_072, 1);
        assert!(x < 131_072 && y == 0);
        let identity = KaleidoscopeGrade::new([0., 0.], 100., 1, 0., false).unwrap();
        assert_eq!(
            crate::adjustment::render_op_f32_scratch_frames(&crate::EffectRenderOp::Kaleidoscope {
                grade: identity
            }),
            0
        );
    }

    #[test]
    fn rotation_turns_the_fold() {
        let base = grade(2, 100.0, 0.0);
        let turned = grade(2, 100.0, 45.0);
        assert_ne!(
            base.source_pixel(3, 0, 4, 4),
            turned.source_pixel(3, 0, 4, 4)
        );
    }
}
