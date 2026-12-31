//! A procedural generator authors samples on a physical plane. Its aperture
//! may be smaller or larger than the host's current working raster. Keep
//! allocation, stage translation and preview sampling outside the grade.

use mondrian_core::ImageSampling;
use std::hash::{Hash, Hasher};

/// Full-resolution source aperture, centred on the project canvas.
/// The pixel aspect ratio is physical pixel width divided by height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratorAperture {
    width: u32,
    height: u32,
    pixel_aspect: f64,
}

/// An authored source dimension or pixel aspect is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid generator aperture {0}")]
pub struct GeneratorApertureError(&'static str);

impl GeneratorAperture {
    /// Maximum authored dimension in pixels. No allocation is made at this size.
    pub const MAX_DIMENSION: u32 = 32_768;
    /// Inclusive bounds on the width-to-height ratio of a pixel.
    pub const PIXEL_ASPECT: (f64, f64) = (0.1, 10.);

    /// Validate a fixed aperture, preserving the authored pixel aspect.
    pub fn new(width: u32, height: u32, pixel_aspect: f64) -> Result<Self, GeneratorApertureError> {
        if !(1..=Self::MAX_DIMENSION).contains(&width) {
            return Err(GeneratorApertureError("width"));
        }
        if !(1..=Self::MAX_DIMENSION).contains(&height) {
            return Err(GeneratorApertureError("height"));
        }
        if !(Self::PIXEL_ASPECT.0..=Self::PIXEL_ASPECT.1).contains(&pixel_aspect) {
            return Err(GeneratorApertureError("pixel_aspect"));
        }
        Ok(Self { width, height, pixel_aspect })
    }

    /// Resolution in full-resolution source samples.
    pub const fn dimensions(self) -> [u32; 2] {
        [self.width, self.height]
    }
    /// Width of one authored pixel relative to its height.
    pub const fn pixel_aspect(self) -> f64 {
        self.pixel_aspect
    }
}

impl Default for GeneratorAperture {
    fn default() -> Self {
        Self { width: 1920, height: 1080, pixel_aspect: 1. }
    }
}

// The constructor admits only strictly positive finite ratios.
impl Eq for GeneratorAperture {}
impl Hash for GeneratorAperture {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.dimensions().hash(state);
        self.pixel_aspect.to_bits().hash(state);
    }
}

/// A half-open interval of covered pixels with analytic coverage on its
/// boundary. Resolve in f64 before uploading to avoid losing subpixel edges
/// at large stage offsets. A one-pixel interval carries the same integral at
/// both ends, which must be applied only once.
#[derive(Clone, Copy)]
pub(crate) struct CoveredAxis {
    pub start: usize,
    pub end: usize,
    pub first: f32,
    pub last: f32,
}

impl CoveredAxis {
    fn clipped(left: f64, right: f64, extent: usize) -> Self {
        let left = left.clamp(0., extent as f64);
        let right = right.clamp(0., extent as f64);
        if right <= left {
            return Self { start: 0, end: 0, first: 0., last: 0. };
        }
        let start = left.floor() as usize;
        let end = right.ceil() as usize;
        Self {
            start,
            end,
            first: (right.min(start as f64 + 1.) - left) as f32,
            last: (right - left.max(end as f64 - 1.)) as f32,
        }
    }

    #[inline]
    pub fn coverage(self, index: usize) -> f32 {
        if index < self.start || index >= self.end {
            0.
        } else if index == self.start {
            self.first
        } else if index + 1 == self.end {
            self.last
        } else {
            1.
        }
    }
}

/// Aperture edges and size in the current stage's sampling coordinates.
pub(crate) struct ProjectedAperture {
    pub origin: [f64; 2],
    pub size: [f64; 2],
    pub pitch: [f64; 2],
    pub axes: [CoveredAxis; 2],
}

impl ProjectedAperture {
    pub fn new(
        fixed: Option<GeneratorAperture>,
        primary: [f64; 2],
        stage_origin: [f64; 2],
        extent: [usize; 2],
        sampling: ImageSampling,
    ) -> Self {
        let [sx, sy] = sampling.render_scale();
        let par = sampling.sample_aspect_ratio();
        let pitch = [
            f64::from(par.numerator()) / f64::from(par.denominator()) / sx.to_f64(),
            1. / sy.to_f64(),
        ];
        let Some(aperture) = fixed else {
            // In project mode a bounds effect may request additional samples
            // outside the primary raster. Keep the procedural field unbounded.
            return Self {
                origin: stage_origin.map(|v| -v),
                size: primary,
                pitch,
                axes: extent.map(|end| CoveredAxis { start: 0, end, first: 1., last: 1. }),
            };
        };
        let size = [
            f64::from(aperture.width) * aperture.pixel_aspect / pitch[0],
            f64::from(aperture.height) / pitch[1],
        ];
        let origin = std::array::from_fn(|i| 0.5 * (primary[i] - size[i]) - stage_origin[i]);
        let axes = std::array::from_fn(|i| {
            CoveredAxis::clipped(origin[i], origin[i] + size[i], extent[i])
        });
        Self { origin, size, pitch, axes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{Rational, SampleAspectRatio};

    #[test]
    fn invalid_apertures_cannot_reach_projection() {
        for (width, height, par) in [(0, 5, 1.), (5, 32769, 1.), (5, 5, f64::NAN), (5, 5, 0.)] {
            assert!(GeneratorAperture::new(width, height, par).is_err());
        }
    }

    #[test]
    fn physical_aperture_accounts_for_pixel_aspect_proxy_and_signed_stage_once() {
        let sampling = ImageSampling::new(
            SampleAspectRatio::new(3, 2).unwrap(),
            [Rational::new(1, 2), Rational::new(1, 4)],
        )
        .unwrap();
        let projected = ProjectedAperture::new(
            Some(GeneratorAperture::new(9, 1, 2.).unwrap()),
            [10., 7.],
            [-0.5, 1.],
            [12, 8],
            sampling,
        );
        assert_eq!(projected.size, [6., 0.25]);
        assert_eq!(projected.origin, [2.5, 2.375]);
        let [x, y] = projected.axes;
        assert_eq!(
            (
                x.coverage(1),
                x.coverage(2),
                x.coverage(3),
                x.coverage(8),
                x.coverage(9)
            ),
            (0., 0.5, 1., 0.5, 0.)
        );
        assert_eq!(
            (y.coverage(1), y.coverage(2), y.coverage(3)),
            (0., 0.25, 0.)
        );
    }
}
