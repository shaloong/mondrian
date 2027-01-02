use mondrian_core::ImageSampling;

use super::{associate, finish, CleanPlateError};
use crate::{
    EffectFloatFrameView, EffectFrameExtent, EffectFrameTileF32, EffectPixelRoi,
    EffectProcessorControl,
};
use mondrian_core::ColorFrameAlpha;

/// Inverse translation on one actual grid. Coordinates refer to complete-frame
/// texels even when the caller materializes only a source tile.
#[derive(Clone, Copy, Debug)]
pub struct CleanPlateReprojection {
    extent: EffectFrameExtent,
    sampling: ImageSampling,
    shift: [f32; 2],
    step: [f32; 2],
    edge_extension: f32,
}

impl CleanPlateReprojection {
    /// Resolve the normalized reference offset and edge extension on the sampled raster.
    pub fn new(
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        normalized_source_offset: [f64; 2],
        edge_extension: f32,
    ) -> Result<Self, CleanPlateError> {
        let size = [extent.width(), extent.height()];
        let shift = std::array::from_fn(|axis| {
            (normalized_source_offset[axis] * f64::from(size[axis])) as f32
        });
        let [x, y] = sampling.render_scale().map(|scale| scale.to_f64());
        let step = [
            (sampling.sample_aspect_ratio().to_f64() / x) as f32,
            y.recip() as f32,
        ];
        if extent.is_empty()
            || !shift.iter().all(|value| value.is_finite())
            || !step.iter().all(|&value| value.is_finite() && value > 0.0)
            || !(0.0..=100.0).contains(&edge_extension)
        {
            return Err(CleanPlateError::Reprojection);
        }
        Ok(Self { extent, sampling, shift, step, edge_extension })
    }

    /// Return the tap bounds for this destination band. `None` is a proved
    /// transparent band and needs no input lease or pixel storage.
    pub fn source_roi(
        self,
        band: EffectPixelRoi,
    ) -> Result<Option<EffectPixelRoi>, CleanPlateError> {
        if band.is_empty() || !contains(self.extent.full_frame_roi(), band) {
            return Err(CleanPlateError::BandRegion);
        }
        let Some((x, width)) = self.source_axis(0, band.x(), band.width(), self.extent.width())
        else {
            return Ok(None);
        };
        let Some((y, height)) = self.source_axis(1, band.y(), band.height(), self.extent.height())
        else {
            return Ok(None);
        };
        Ok(Some(EffectPixelRoi::new(x, y, width, height)))
    }

    /// Return the exact Float32 texel translation, physical sample step and edge
    /// expansion already used by the CPU sampler for this grid.
    pub fn gpu_controls(self) -> ([f32; 2], [f32; 2], f32) {
        (self.shift, self.step, self.edge_extension)
    }

    /// Validate and borrow a complete entering raster once, then align any number
    /// of its bands without copying pixel storage or revalidating the frame.
    pub fn bind_frame_f32<'a>(
        self,
        source: EffectFloatFrameView<'a>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<CleanPlateAlignedFrame<'a>, CleanPlateError> {
        if source.extent() != self.extent || source.sampling() != self.sampling {
            return Err(CleanPlateError::MissingSourceTaps);
        }
        if !matches!(
            source.format().alpha(),
            ColorFrameAlpha::StraightCoverage | ColorFrameAlpha::Opaque
        ) {
            return Err(CleanPlateError::InputAlpha);
        }
        source
            .validate_controlled(&mut || control.checkpoint().map_err(CleanPlateError::Stopped))?;
        Ok(CleanPlateAlignedFrame {
            reprojection: self,
            pixels: source.pixels(),
            occlusion: None,
        })
    }

    /// Resolve an aligned straight RGBA band from a validated temporal tile.
    /// The caller can discard `output` after any cooperative stop.
    pub fn write_band_f32(
        self,
        band: EffectPixelRoi,
        source: Option<&EffectFrameTileF32>,
        output: &mut [[f32; 4]],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), CleanPlateError> {
        let required = self.source_roi(band)?;
        let source = if let Some(required) = required {
            let source = source
                .filter(|source| {
                    source.frame_extent() == self.extent
                        && source.sampling() == self.sampling
                        && contains(source.roi(), required)
                })
                .ok_or(CleanPlateError::MissingSourceTaps)?;
            Some((source.roi(), source.pixels()))
        } else {
            None
        };
        self.write_pixels(band, source, None, output, control)
    }

    fn write_pixels(
        self,
        band: EffectPixelRoi,
        source: Option<(EffectPixelRoi, &[[f32; 4]])>,
        occlusion: Option<&[f32]>,
        output: &mut [[f32; 4]],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), CleanPlateError> {
        let width = band.width() as usize;
        if width.checked_mul(band.height() as usize) != Some(output.len()) {
            return Err(CleanPlateError::BandLength);
        }
        if let Some((region, pixels)) = source
            && self.shift == [0.0; 2]
        {
            let stride = region.width() as usize;
            for (row, destination) in output.chunks_exact_mut(width).enumerate() {
                let start = (band.y() - region.y()) as usize * stride
                    + row * stride
                    + (band.x() - region.x()) as usize;
                for (chunk, (src, dst)) in pixels[start..start + width]
                    .chunks(256)
                    .zip(destination.chunks_mut(256))
                    .enumerate()
                {
                    control.checkpoint().map_err(CleanPlateError::Stopped)?;
                    if let Some(mask) = occlusion {
                        for ((sample, output), &alpha) in
                            src.iter().copied().zip(dst).zip(&mask[start + chunk * 256..])
                        {
                            *output = if alpha > 0. {
                                super::occlusion::MISSING
                            } else {
                                finish(associate(sample))
                            };
                        }
                    } else {
                        for (sample, output) in src.iter().copied().zip(dst) {
                            *output = finish(associate(sample));
                        }
                    }
                }
            }
            return Ok(());
        }
        for (index, pixel) in output.iter_mut().enumerate() {
            if index.is_multiple_of(256) {
                control.checkpoint().map_err(CleanPlateError::Stopped)?;
            }
            let unsupported = if occlusion.is_some() {
                super::occlusion::MISSING
            } else {
                [0.; 4]
            };
            *pixel = source.map_or(unsupported, |(region, pixels)| {
                self.sample(
                    [
                        band.x() + (index % width) as u32,
                        band.y() + (index / width) as u32,
                    ],
                    region,
                    pixels,
                    occlusion,
                )
            });
        }
        Ok(())
    }

    fn source_axis(
        self,
        axis: usize,
        origin: u32,
        size: u32,
        source_size: u32,
    ) -> Option<(u32, u32)> {
        let last = i64::from(source_size - 1);
        let first_tap = (origin as f32 + self.shift[axis]).floor() as i64;
        let last_destination = origin + (size - 1);
        let last_tap = (last_destination as f32 + self.shift[axis]).ceil() as i64;
        // Outside taps within the extension ramp may still clamp to an edge.
        let reach = (self.edge_extension / self.step[axis]).ceil() as i64;
        if last_tap < -reach || first_tap > last.saturating_add(reach) {
            return None;
        }
        let first_tap = first_tap.clamp(0, last) as u32;
        let last_tap = last_tap.clamp(0, last) as u32;
        Some((first_tap, last_tap - first_tap + 1))
    }

    fn sample(
        self,
        target: [u32; 2],
        region: EffectPixelRoi,
        source: &[[f32; 4]],
        occlusion: Option<&[f32]>,
    ) -> [f32; 4] {
        let x = self.axis_taps(0, target[0], self.extent.width());
        let y = self.axis_taps(1, target[1], self.extent.height());
        let mut result = [0.0; 4];
        let mut supported = false;
        for vertical in y {
            for horizontal in x {
                let weight = horizontal.phase_weight
                    * vertical.phase_weight
                    * horizontal.edge_weight.min(vertical.edge_weight);
                if weight <= 0.0 {
                    continue;
                }
                supported = true;
                let index = (vertical.coordinate - region.y()) as usize * region.width() as usize
                    + (horizontal.coordinate - region.x()) as usize;
                // A positive-weight tap touching the target contaminates this
                // reference. Never reclassify it as a transparent texel.
                if occlusion.is_some_and(|mask| mask[index] > 0.) {
                    return super::occlusion::MISSING;
                }
                for (total, channel) in result.iter_mut().zip(associate(source[index])) {
                    *total += channel * weight;
                }
            }
        }
        if occlusion.is_some() && !supported {
            super::occlusion::MISSING
        } else {
            finish(result)
        }
    }

    fn axis_taps(self, axis: usize, index: u32, extent: u32) -> [Tap; 2] {
        let position = index as f32 + self.shift[axis];
        let start = position.floor();
        let phase = position - start;
        let weights = [1.0 - phase, phase];
        std::array::from_fn(|tap| {
            let position = (start as i64).saturating_add(tap as i64);
            let coordinate = position.clamp(0, i64::from(extent - 1));
            let step = self.step[axis];
            let distance = position.abs_diff(coordinate) as f32 * step;
            let edge_weight = (1.0 + (self.edge_extension - distance) / step).clamp(0.0, 1.0);
            Tap {
                coordinate: coordinate as u32,
                phase_weight: weights[tap],
                edge_weight,
            }
        })
    }
}

/// A validated borrow of one complete Float32 entering raster.
pub struct CleanPlateAlignedFrame<'a> {
    reprojection: CleanPlateReprojection,
    pixels: &'a [[f32; 4]],
    occlusion: Option<&'a [f32]>,
}

impl<'a> CleanPlateAlignedFrame<'a> {
    /// A visibility predicate lives only for this source. It does not alter
    /// alpha or any shared decoder/cache storage.
    pub fn with_occlusion(mut self, coverage: Option<&'a [f32]>) -> Result<Self, CleanPlateError> {
        if coverage.is_some_and(|m| m.len() != self.pixels.len()) {
            return Err(CleanPlateError::BandLength);
        }
        self.occlusion = coverage;
        Ok(self)
    }

    /// Full source-grid coverage for device upload.
    pub fn occlusion(&self) -> Option<&[f32]> {
        self.occlusion
    }

    /// Borrow the validated original raster in complete-grid row order.
    pub fn source_pixels(&self) -> &[[f32; 4]] {
        self.pixels
    }

    /// Materialize only the requested work band from the validated source.
    pub fn write_band_f32(
        &self,
        band: EffectPixelRoi,
        output: &mut [[f32; 4]],
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<(), CleanPlateError> {
        let source = self
            .reprojection
            .source_roi(band)?
            .map(|_| (self.reprojection.extent.full_frame_roi(), self.pixels));
        self.reprojection.write_pixels(band, source, self.occlusion, output, control)
    }
}

#[derive(Clone, Copy)]
struct Tap {
    coordinate: u32,
    phase_weight: f32,
    edge_weight: f32,
}

fn contains(outer: EffectPixelRoi, inner: EffectPixelRoi) -> bool {
    let right = |roi: EffectPixelRoi| u64::from(roi.x()) + u64::from(roi.width());
    let bottom = |roi: EffectPixelRoi| u64::from(roi.y()) + u64::from(roi.height());
    inner.x() >= outer.x()
        && inner.y() >= outer.y()
        && right(inner) <= right(outer)
        && bottom(inner) <= bottom(outer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{Rational, SampleAspectRatio, TimelineTime};

    fn tile(
        extent: EffectFrameExtent,
        sampling: ImageSampling,
        roi: EffectPixelRoi,
        pixels: Vec<[f32; 4]>,
    ) -> EffectFrameTileF32 {
        EffectFrameTileF32::new(TimelineTime::ZERO, extent, sampling, roi, 17, pixels).unwrap()
    }

    #[test]
    fn fractional_alignment_uses_the_original_grid_of_a_cropped_tile() {
        let extent = EffectFrameExtent::new(8, 6);
        let sampling = ImageSampling::UNIT_SQUARE;
        let grid = CleanPlateReprojection::new(extent, sampling, [0.5 / 8.0, 0.0], 0.0).unwrap();
        let band = EffectPixelRoi::new(3, 2, 1, 1);
        let roi = grid.source_roi(band).unwrap().unwrap();
        assert_eq!(roi, EffectPixelRoi::new(3, 2, 2, 1));
        let source = tile(
            extent,
            sampling,
            roi,
            vec![[4.0, -1.0, 0.5, 1.0], [27.0, 18.0, 4.0, 0.0]],
        );
        let mut output = [[0.0; 4]];
        grid.write_band_f32(
            band,
            Some(&source),
            &mut output,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
        assert_eq!(output, [[4.0, -1.0, 0.5, 0.5]]);
    }

    #[test]
    fn edge_extension_observes_physical_sample_spacing() {
        let extent = EffectFrameExtent::new(4, 3);
        let sampling = ImageSampling::new(
            SampleAspectRatio::SQUARE,
            [Rational::new(1, 2), Rational::new(1, 1)],
        )
        .unwrap();
        let band = EffectPixelRoi::new(0, 1, 1, 1);
        let mut output = [[-1.0; 4]];
        let disjoint = CleanPlateReprojection::new(extent, sampling, [-0.25, 0.0], 0.0).unwrap();
        assert!(disjoint.source_roi(band).unwrap().is_none());
        disjoint
            .write_band_f32(
                band,
                None,
                &mut output,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output, [[0.0; 4]]);
        let extended = CleanPlateReprojection::new(extent, sampling, [-0.25, 0.0], 1.0).unwrap();
        assert_eq!(extended.source_roi(band).unwrap(), Some(band));
        let source = tile(extent, sampling, band, vec![[2.0, 0.0, 0.0, 1.0]]);
        extended
            .write_band_f32(
                band,
                Some(&source),
                &mut output,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        assert_eq!(output, [[2.0, 0.0, 0.0, 0.5]]);
    }

    #[test]
    fn missing_source_taps_leave_the_destination_untouched() {
        let extent = EffectFrameExtent::new(8, 6);
        let sampling = ImageSampling::UNIT_SQUARE;
        let grid = CleanPlateReprojection::new(extent, sampling, [0.5 / 8.0, 0.0], 0.0).unwrap();
        let band = EffectPixelRoi::new(3, 2, 1, 1);
        let source = tile(extent, sampling, band, vec![[1.0; 4]]);
        let mut output = [[-1.0; 4]];
        assert!(matches!(
            grid.write_band_f32(
                band,
                Some(&source),
                &mut output,
                &mut EffectProcessorControl::uncancelled()
            ),
            Err(CleanPlateError::MissingSourceTaps)
        ));
        assert_eq!(output, [[-1.0; 4]]);
    }

    #[test]
    fn stitching_independent_temporal_tiles_matches_the_complete_grid() {
        let extent = EffectFrameExtent::new(11, 7);
        let sampling = ImageSampling::UNIT_SQUARE;
        let grid =
            CleanPlateReprojection::new(extent, sampling, [0.4 / 11.0, -0.7 / 7.0], 1.5).unwrap();
        let pixels: Vec<_> = (0..77)
            .map(|i| {
                [
                    i as f32 / 29.0,
                    -(i as f32) / 41.0,
                    0.3,
                    (i % 9) as f32 / 8.0,
                ]
            })
            .collect();
        let complete = tile(extent, sampling, extent.full_frame_roi(), pixels.clone());
        let mut control = EffectProcessorControl::uncancelled();
        let mut full_output = [[0.0; 4]; 77];
        grid.write_band_f32(
            extent.full_frame_roi(),
            Some(&complete),
            &mut full_output,
            &mut control,
        )
        .unwrap();
        let mut stitched = [[0.0; 4]; 77];
        for (first, height) in [(0, 2), (2, 2), (4, 2), (6, 1)] {
            let band = EffectPixelRoi::new(0, first, 11, height);
            let roi = grid.source_roi(band).unwrap().unwrap();
            let crop = (roi.y()..roi.y() + roi.height())
                .flat_map(|y| {
                    let offset = (y * 11 + roi.x()) as usize;
                    pixels[offset..offset + roi.width() as usize].iter().copied()
                })
                .collect();
            let source = tile(extent, sampling, roi, crop);
            grid.write_band_f32(
                band,
                Some(&source),
                &mut stitched[(first * 11) as usize..((first + height) * 11) as usize],
                &mut control,
            )
            .unwrap();
        }
        assert_eq!(full_output, stitched);
    }
}
