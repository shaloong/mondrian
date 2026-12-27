//! Producer-owned continuous support, distinct from allocated pixel storage.

/// Invalid support or placement metadata. No pixel conversion is attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EffectImageSupportError {
    #[error("continuous image region must be finite and ordered")]
    ContinuousRegion,
    #[error("image support pixel region must be ordered")]
    PixelRegion,
    #[error("continuous and pixel support disagree about emptiness")]
    EmptyMismatch,
    #[error("image support placement overflows raster coordinates")]
    CoordinateOverflow,
    #[error("image support cannot retain its continuous region on the new reference plane")]
    ReferenceTranslation,
    #[error("complete image allocation does not contain its support")]
    OutsideAllocation,
}

/// Exact support in a producer's square, unscaled Cartesian image plane.
///
/// X points right and Y up, independently of top-down raster row storage. The
/// reference point gives the raster coordinates of this plane's pixel origin:
/// `raster_x = reference_x + pixel_x`, `raster_y = reference_y - pixel_y`.
/// ImageSampling supplies PAR/render scale; it is not duplicated here.
///
/// The producer supplies the enclosing pixel region using its own grid policy.
/// Its adapter must validate that canonical-to-pixel relationship before creating
/// this value. Core validates finite/order/empty/placement invariants without a
/// second grid inversion or a lossy floating-point origin normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectImageSupport {
    continuous: [f64; 4],
    pixels: [i64; 4],
    reference: [i64; 2],
}
// Construction excludes NaN, so floating-point equality is an equivalence relation.
impl Eq for EffectImageSupport {}

impl EffectImageSupport {
    /// Declare a rectangular raster fully supplied by its producer. This is
    /// for host-owned staging grids, not inference from a native allocation.
    /// `nominal` retains the original reference plane when crops change size.
    pub fn rectangular_raster(
        extent: crate::EffectFrameExtent,
        origin: [i32; 2],
        nominal: crate::EffectFrameExtent,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, EffectImageSupportError> {
        let [x, y] = origin.map(i64::from);
        let bottom = i64::from(nominal.height()) - y - i64::from(extent.height());
        let right = x + i64::from(extent.width());
        let top = i64::from(nominal.height()) - y;
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let par = sampling.sample_aspect_ratio().to_f64();
        Self::new(
            [
                x as f64 * par / sx,
                bottom as f64 / sy,
                right as f64 * par / sx,
                top as f64 / sy,
            ],
            [x, bottom, right, top],
            [0, i64::from(nominal.height())],
        )
    }

    pub fn new(
        continuous: [f64; 4],
        pixels: [i64; 4],
        reference: [i64; 2],
    ) -> Result<Self, EffectImageSupportError> {
        if !continuous.iter().all(|v| v.is_finite())
            || continuous[0] > continuous[2]
            || continuous[1] > continuous[3]
        {
            return Err(EffectImageSupportError::ContinuousRegion);
        }
        if pixels[0] > pixels[2] || pixels[1] > pixels[3] {
            return Err(EffectImageSupportError::PixelRegion);
        }
        let value = Self { continuous, pixels, reference };
        if value.is_empty() != (pixels[0] == pixels[2] || pixels[1] == pixels[3]) {
            return Err(EffectImageSupportError::EmptyMismatch);
        }
        value.raster_bounds()?;
        Ok(value)
    }
    pub const fn continuous_region(self) -> [f64; 4] {
        self.continuous
    }
    pub const fn pixel_region(self) -> [i64; 4] {
        self.pixels
    }
    pub const fn raster_reference(self) -> [i64; 2] {
        self.reference
    }
    /// Express this support using another reference on the same raster plane.
    ///
    /// Pixel placement, sampling and owned storage do not move. Cartesian
    /// coordinates change with the reference; `sampling` must be the producer's
    /// actual sampling. Unchanged axes retain their continuous bits, including
    /// very small intervals. A changed axis refuses nonfinite values or interval
    /// collapse rather than turning nonempty support into empty support.
    ///
    /// This does not choose or invert a pixel-enclosure policy. The consuming
    /// adapter still validates the translated region against its own grid.
    pub fn rebase_raster_reference(
        self,
        reference: [i64; 2],
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, EffectImageSupportError> {
        if reference == self.reference {
            return Ok(self);
        }
        // Differences may exceed i64 even when the final coordinates fit.
        let offset = [
            i128::from(self.reference[0]) - i128::from(reference[0]),
            i128::from(reference[1]) - i128::from(self.reference[1]),
        ];
        let mut pixels = self.pixels;
        for (index, value) in pixels.iter_mut().enumerate() {
            *value = i64::try_from(i128::from(*value) + offset[index % 2])
                .map_err(|_| EffectImageSupportError::CoordinateOverflow)?;
        }
        let [sx, sy] = sampling.render_scale().map(|v| v.to_f64());
        let delta = [
            offset[0] as f64 * sampling.sample_aspect_ratio().to_f64() / sx,
            offset[1] as f64 / sy,
        ];
        let mut continuous = self.continuous;
        for axis in 0..2 {
            if offset[axis] == 0 {
                continue;
            }
            let (lo, hi) = (continuous[axis], continuous[axis + 2]);
            let (next_lo, next_hi) = (lo + delta[axis], hi + delta[axis]);
            if !next_lo.is_finite() || !next_hi.is_finite() || (lo < hi && next_lo >= next_hi) {
                return Err(EffectImageSupportError::ReferenceTranslation);
            }
            continuous[axis] = next_lo;
            continuous[axis + 2] = next_hi;
        }
        Self::new(continuous, pixels, reference)
    }
    pub fn is_empty(self) -> bool {
        self.continuous[0] == self.continuous[2] || self.continuous[1] == self.continuous[3]
    }
    /// The support's integer enclosure on its current top-down raster plane.
    /// Empty support retains its exact continuous metadata but invents no raster.
    pub fn raster_bounds(self) -> Result<Option<[i64; 4]>, EffectImageSupportError> {
        if self.is_empty() {
            return Ok(None);
        }
        let bounds = [
            self.reference[0].checked_add(self.pixels[0]),
            self.reference[1].checked_sub(self.pixels[3]),
            self.reference[0].checked_add(self.pixels[2]),
            self.reference[1].checked_sub(self.pixels[1]),
        ];
        let [Some(x1), Some(y1), Some(x2), Some(y2)] = bounds else {
            return Err(EffectImageSupportError::CoordinateOverflow);
        };
        Ok(Some([x1, y1, x2, y2]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        EffectColorDomain, EffectFloatFrame, EffectFloatImage, EffectFloatImageLayout,
        EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling};
    fn format() -> EffectValueFormat {
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::PremultipliedFloat,
        )
    }
    #[test]
    fn rebasing_preserves_placement_with_actual_par_and_axis_scales() {
        use mondrian_core::{Rational, SampleAspectRatio};
        for (sampling, region, expected) in [
            (
                ImageSampling::UNIT_SQUARE,
                [-1.875, -0.875, 1.875, 1.875],
                [2.125, 5.125, 5.875, 7.875],
            ),
            (
                ImageSampling::new(
                    SampleAspectRatio::new(3, 2).unwrap(),
                    [Rational::new(1, 2), Rational::new(1, 4)],
                )
                .unwrap(),
                [-5.625, -3.5, 5.625, 7.5],
                [6.375, 20.5, 17.625, 31.5],
            ),
        ] {
            let original = EffectImageSupport::new(region, [-2, -1, 2, 2], [9, 3]).unwrap();
            let projected = original.rebase_raster_reference([5, 9], sampling).unwrap();
            assert_eq!(projected.raster_reference(), [5, 9]);
            assert_eq!(projected.pixel_region(), [2, 5, 6, 8]);
            assert_eq!(
                projected.continuous_region().map(f64::to_bits),
                expected.map(f64::to_bits)
            );
            assert_eq!(original.raster_bounds().unwrap(), Some([7, 1, 11, 4]));
            assert_eq!(projected.raster_bounds(), original.raster_bounds());
            assert_eq!(
                projected.rebase_raster_reference([9, 3], sampling).unwrap(),
                original
            );
        }
    }
    #[test]
    fn rebasing_unchanged_axes_preserves_tiny_regions_and_signed_zero_bits() {
        let support =
            EffectImageSupport::new([-0., 1e-300, 0.875, 1e-200], [0, 0, 1, 1], [9, 3]).unwrap();
        let same = support.rebase_raster_reference([9, 3], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(
            same.continuous_region().map(f64::to_bits),
            support.continuous_region().map(f64::to_bits)
        );
        let moved_x = support.rebase_raster_reference([0, 3], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(
            [
                moved_x.continuous_region()[1],
                moved_x.continuous_region()[3]
            ]
            .map(f64::to_bits),
            [1e-300, 1e-200].map(f64::to_bits)
        );
        assert_eq!(moved_x.raster_bounds(), support.raster_bounds());
        assert_eq!(
            support.rebase_raster_reference([9, 4], ImageSampling::UNIT_SQUARE),
            Err(EffectImageSupportError::ReferenceTranslation)
        );
        assert!(
            !support.is_empty(),
            "failed translation cannot rewrite the producer fact"
        );
    }
    #[test]
    fn rebasing_empty_support_retains_metadata_without_fabricating_pixels() {
        let original = EffectImageSupport::new([0.5, 0.5, 0.5, 1.5], [0; 4], [5, 8]).unwrap();
        let projected =
            original.rebase_raster_reference([0, 4], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(projected.continuous_region(), [5.5, -3.5, 5.5, -2.5]);
        assert_eq!(projected.pixel_region(), [5, -4, 5, -4]);
        assert!(projected.is_empty());
        assert_eq!(projected.raster_bounds().unwrap(), None);
        let image = EffectFloatImage::empty(format(), ImageSampling::UNIT_SQUARE)
            .unwrap()
            .with_support(projected)
            .unwrap();
        assert_eq!(image.layout().support(), Some(projected));
        assert_eq!(image.retained_bytes(), 0);
        assert!(image.image().is_none());
    }
    #[test]
    fn rebasing_checks_final_integer_coordinates_without_a_narrow_intermediate() {
        let original = EffectImageSupport::new(
            [(i64::MIN + 2048) as f64, -1., (i64::MIN + 4096) as f64, 1.],
            [i64::MIN + 2048, -1, i64::MIN + 4096, 1],
            [i64::MAX, 0],
        )
        .unwrap();
        // MAX - (-1) exceeds i64, but the resulting support coordinates fit.
        let projected =
            original.rebase_raster_reference([-1, 0], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(projected.pixel_region(), [2048, -1, 4096, 1]);
        assert_eq!(projected.continuous_region(), [2048., -1., 4096., 1.]);
        assert_eq!(
            projected.raster_bounds().unwrap(),
            Some([2047, -1, 4095, 1])
        );
        assert_eq!(projected.raster_bounds(), original.raster_bounds());
        let small = EffectImageSupport::new([0., 0., 1., 1.], [0, 0, 1, 1], [0, 1]).unwrap();
        assert_eq!(
            small.rebase_raster_reference([i64::MIN, 1], ImageSampling::UNIT_SQUARE),
            Err(EffectImageSupportError::CoordinateOverflow)
        );
    }
    #[test]
    fn rebasing_allows_ordinary_float_rounding_without_requiring_bit_exact_inverse() {
        let support = EffectImageSupport::new([0.1, 0.2, 0.9, 1.8], [0, 0, 1, 2], [0, 2]).unwrap();
        let projected =
            support.rebase_raster_reference([1, 3], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(projected.raster_bounds(), support.raster_bounds());
        assert_eq!(projected.pixel_region(), [-1, 1, 0, 3]);
        assert!(!projected.is_empty());
        assert!(projected.continuous_region().iter().all(|v| v.is_finite()));
        let restored =
            projected.rebase_raster_reference([0, 2], ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(restored.raster_bounds(), support.raster_bounds());
        // The fixture exercises ordinary rounding; the API need not reproduce
        // that loss if a future representation can retain more information.
        assert_ne!((0.1_f64 - 1.) + 1., 0.1_f64);
    }
    #[test]
    fn exact_support_keeps_its_basis_instead_of_normalizing_floats() {
        let region = [-1.875, 1e-300, 1.875, 1e-200];
        assert_eq!(
            3. - region[1],
            3. - region[3],
            "the lossy normalization would erase this support"
        );
        let support = EffectImageSupport::new(region, [-2, 0, 2, 1], [9, 3]).unwrap();
        assert_eq!(
            support.continuous_region().map(f64::to_bits),
            region.map(f64::to_bits)
        );
        assert_eq!(support.pixel_region(), [-2, 0, 2, 1]);
        assert_eq!(support.raster_reference(), [9, 3]);
        assert_eq!(support.raster_bounds().unwrap(), Some([7, 2, 11, 3]));
        let allocation = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(6, 3), [6, 1])),
            format(),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        assert_eq!(
            allocation.support(),
            None,
            "allocation is not continuous support authority"
        );
        let layout = allocation.with_support(support).unwrap();
        assert_eq!(layout.support(), Some(support));
        assert_ne!(layout, allocation);
        assert_eq!(
            layout.raster(),
            allocation.raster(),
            "allocation may exceed support"
        );
    }
    #[test]
    fn invalid_support_and_incoherent_allocation_are_refused() {
        use EffectImageSupportError as E;
        for region in [
            [f64::NAN, 0., 1., 1.],
            [0., 0., f64::INFINITY, 1.],
            [1., 0., 0., 1.],
        ] {
            assert_eq!(
                EffectImageSupport::new(region, [0, 0, 1, 1], [0, 0]),
                Err(E::ContinuousRegion)
            );
        }
        assert_eq!(
            EffectImageSupport::new([0., 0., 1., 1.], [1, 0, 0, 1], [0, 0]),
            Err(E::PixelRegion)
        );
        assert_eq!(
            EffectImageSupport::new([0., 0., 0., 1.], [0, 0, 1, 1], [0, 0]),
            Err(E::EmptyMismatch)
        );
        assert_eq!(
            EffectImageSupport::new([0., 0., 1., 1.], [0, 0, 0, 1], [0, 0]),
            Err(E::EmptyMismatch)
        );
        assert_eq!(
            EffectImageSupport::new([0., 0., 1., 1.], [0, 0, 1, 1], [i64::MAX, 0]),
            Err(E::CoordinateOverflow)
        );
        let support = EffectImageSupport::new([0., 0., 1., 1.], [0, 0, 1, 1], [0, 1]).unwrap();
        let absent =
            EffectFloatImageLayout::new(None, format(), ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(absent.with_support(support), Err(E::EmptyMismatch));
        let elsewhere = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(1, 1), [2, 2])),
            format(),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        assert_eq!(elsewhere.with_support(support), Err(E::OutsideAllocation));
    }
    #[test]
    fn owned_pixels_and_support_share_one_payload_without_a_copy() {
        let frame = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 2),
            format(),
            ImageSampling::UNIT_SQUARE,
            vec![[-2., 4., 0.5, 1.5]; 4],
        )
        .unwrap();
        let pointer = frame.pixels().as_ptr();
        let bytes = frame.retained_bytes();
        let image = EffectFloatImage::from_frame(frame, [2, 4]).unwrap();
        assert_eq!(image.layout().support(), None);
        let support =
            EffectImageSupport::new([-0.875, -0.875, 0.875, 0.875], [-1, -1, 1, 1], [3, 5])
                .unwrap();
        let image = image.with_support(support).unwrap();
        let layout = image.layout();
        assert_eq!(layout.support(), Some(support));
        assert_eq!(image.retained_bytes(), bytes);
        assert_eq!(image.image().unwrap().0.pixels().as_ptr(), pointer);
        let (frame, origin) = image.into_image().unwrap();
        assert_eq!(origin, [2, 4]);
        assert_eq!(frame.pixels().as_ptr(), pointer);
        assert_eq!(
            layout.support(),
            Some(support),
            "immutable metadata survives pixel ownership transfer"
        );
    }
    #[test]
    fn defined_empty_support_is_distinct_from_unknown_allocation_metadata() {
        let support = EffectImageSupport::new([0.5, 0.5, 0.5, 1.5], [0; 4], [5, 8]).unwrap();
        assert!(support.is_empty());
        assert_eq!(support.raster_bounds().unwrap(), None);
        let unknown = EffectFloatImage::empty(format(), ImageSampling::UNIT_SQUARE).unwrap();
        assert_eq!(unknown.layout().support(), None);
        let known = unknown.with_support(support).unwrap();
        assert_eq!(known.layout().support(), Some(support));
        assert_eq!(known.layout().raster(), None);
        assert_eq!(known.layout().pixel_bytes(), 0);
        assert_eq!(known.retained_bytes(), 0);
        assert!(known.image().is_none());
        let allocated = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(1, 1), [0, 0])),
            format(),
            ImageSampling::UNIT_SQUARE,
        )
        .unwrap();
        assert_eq!(
            allocated.with_support(support),
            Err(EffectImageSupportError::EmptyMismatch)
        );
    }
}
