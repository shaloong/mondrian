//! Regrid a completed Clip picture at the consuming invocation's boundary.
use super::*;
use mondrian_core::{ImageSampling, Rational};
use mondrian_effects::{EffectFloatImage, EffectFloatImageLayout, EffectImageSupport};

#[derive(Clone, Copy)]
pub(super) struct PictureGrid {
    scale: [Rational; 2],
    reference_height: u32,
}

impl PictureGrid {
    pub(super) fn for_request(
        input: EffectProcessorInputRequest,
        control: &EffectProcessorControl<'_>,
    ) -> Self {
        Self {
            scale: input.sampling.render_scale(),
            // Shared input requests replace frame_extent with the completed
            // producer's extent. The waiting consumer still owns this plane.
            reference_height: control
                .invocation_reference_extent()
                .unwrap_or(input.frame_extent)
                .height(),
        }
    }

    pub(super) fn matches_sampling(self, sampling: ImageSampling) -> bool {
        sampling.render_scale() == self.scale
    }

    pub(super) fn layout(
        self,
        source: EffectFloatImageLayout,
    ) -> Result<EffectFloatImageLayout, EffectTemporalExecutionError> {
        let from = source.sampling();
        if self.matches_sampling(from) {
            return Ok(source);
        }
        let sampling =
            ImageSampling::new(from.sample_aspect_ratio(), self.scale).map_err(unavailable)?;
        let support = source
            .support()
            .ok_or_else(|| unavailable("Clip image sampling requires producer support"))?;
        let reference = [0, i64::from(self.reference_height)];
        let [old_sx, old_sy] = from.render_scale().map(|v| v.to_f64());
        let [sx, sy] = self.scale.map(|v| v.to_f64());
        let par = from.sample_aspect_ratio().to_f64();
        let [x, y] = support.raster_reference();
        let translation = [
            x as f64 * par / old_sx,
            reference[1] as f64 / sy - y as f64 / old_sy,
        ];
        let mut canonical = support.continuous_region();
        for axis in 0..2 {
            if translation[axis] == 0. {
                continue;
            }
            let [min, max] = [canonical[axis], canonical[axis + 2]];
            canonical[axis] = min + translation[axis];
            canonical[axis + 2] = max + translation[axis];
            if min < max && canonical[axis] >= canonical[axis + 2] {
                return Err(unavailable(
                    "Clip image support collapsed on the consuming raster",
                ));
            }
        }
        let pixels = if support.is_empty() {
            [0; 4]
        } else {
            [
                pixel_edge(canonical[0], par, sx, false)?,
                pixel_edge(canonical[1], 1., sy, false)?,
                pixel_edge(canonical[2], par, sx, true)?,
                pixel_edge(canonical[3], 1., sy, true)?,
            ]
        };
        let support = EffectImageSupport::new(canonical, pixels, reference).map_err(unavailable)?;
        let raster = support
            .raster_bounds()
            .map_err(unavailable)?
            .map(|[x1, y1, x2, y2]| {
                let bad = || unavailable("Clip image sampling overflows raster coordinates");
                Ok::<_, EffectTemporalExecutionError>((
                    EffectFrameExtent::new(
                        u32::try_from(x2 - x1).map_err(|_| bad())?,
                        u32::try_from(y2 - y1).map_err(|_| bad())?,
                    ),
                    [
                        i32::try_from(x1).map_err(|_| bad())?,
                        i32::try_from(y1).map_err(|_| bad())?,
                    ],
                ))
            })
            .transpose()?;
        EffectFloatImageLayout::new(raster, source.format(), sampling)?
            .with_support(support)
            .map_err(unavailable)
    }

    pub(super) fn prepare_input(
        self,
        source: EffectFloatImage,
        input: EffectProcessorInputRequest,
        seed: i64,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let layout = source.layout();
        if self.matches_sampling(layout.sampling()) {
            return PreparedEffectProcessorInput::from_producer_image(source, input, seed, admit);
        }
        let projected = self.layout(layout)?;
        let (extent, origin) = projected.raster().unwrap_or((EffectFrameExtent::new(0, 0), [0, 0]));
        let roi = input.region.pixel_roi(extent, origin)?;
        if roi.is_empty() {
            drop(source);
            return PreparedEffectProcessorInput::from_producer_layout(
                projected, input, seed, admit,
            );
        }
        let frame = crate::timeline_composite::resample_supported_region(
            &source, projected, roi, admit, control,
        )?;
        drop(source);
        PreparedEffectProcessorInput::from_producer_region(projected, frame, input, seed, admit)
    }
}

// Compare against encoded pixel edges rather than rounding an inverse product.
// This preserves the side of a boundary when the inverse rounds to an integer.
// All candidate coordinates and ImageSampling ratios are bounded integers, so
// these products fit binary64 without the balancing needed for arbitrary ABI data.
fn pixel_edge(
    value: f64,
    par: f64,
    scale: f64,
    upper: bool,
) -> Result<i64, EffectTemporalExecutionError> {
    let encode = |pixel: i64| pixel as f64 * par / scale;
    let (mut lo, mut hi) = (i64::from(i32::MIN), i64::from(i32::MAX));
    if !value.is_finite() || value < encode(lo) || value > encode(hi) {
        return Err(unavailable(
            "Clip image support overflows the consuming raster",
        ));
    }
    // Find the greatest encoded edge <= the requested coordinate.
    while lo < hi {
        let mid = lo + (hi - lo + 1) / 2;
        if encode(mid) <= value {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(lo + i64::from(upper && encode(lo) < value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::SampleAspectRatio;
    use mondrian_effects::EffectFloatFrame;

    #[test]
    fn picture_grid_encloses_signed_support_and_preserves_pixel_aspect() {
        let par = SampleAspectRatio::new(2, 1).unwrap();
        let sampling = ImageSampling::new(par, [Rational::new(1, 1); 2]).unwrap();
        let rod = [-3.75, -0.5, 7.75, 4.5];
        let source = EffectFloatImageLayout::new(
            Some((EffectFrameExtent::new(6, 6), [-2, -1])),
            coverage(),
            sampling,
        )
        .unwrap()
        .with_support(EffectImageSupport::new(rod, [-2, -1, 4, 5], [0, 4]).unwrap())
        .unwrap();
        let scale = [Rational::new(1, 2), Rational::new(3, 4)];
        let layout = PictureGrid { scale, reference_height: 3 }.layout(source).unwrap();
        assert_eq!(layout.sampling(), ImageSampling::new(par, scale).unwrap());
        assert_eq!(
            layout.raster(),
            Some((EffectFrameExtent::new(3, 5), [-1, -1]))
        );
        let support = layout.support().unwrap();
        assert_eq!(support.continuous_region(), rod);
        assert_eq!(support.pixel_region(), [-1, -1, 2, 4]);

        let edge = 3. * par.to_f64() / scale[0].to_f64();
        assert_eq!(
            pixel_edge(edge.next_down(), par.to_f64(), scale[0].to_f64(), false).unwrap(),
            2
        );
        assert_eq!(
            pixel_edge(edge.next_up(), par.to_f64(), scale[0].to_f64(), true).unwrap(),
            4
        );
    }

    #[test]
    fn picture_grid_admits_both_frames_and_filters_covered_color() {
        let grid = PictureGrid {
            scale: [Rational::new(1, 2); 2],
            reference_height: 1,
        };
        let source = || {
            let extent = EffectFrameExtent::new(2, 2);
            let sampling = ImageSampling::UNIT_SQUARE;
            let pixels = [[2., -0.25, 1., 1.], [99., 3., -4., 0.]].repeat(2);
            let frame =
                EffectFloatFrame::from_pixels(extent, coverage(), sampling, pixels).unwrap();
            EffectFloatImage::from_frame(frame, [0, 0])
                .unwrap()
                .with_support(
                    EffectImageSupport::rectangular_raster(extent, [0, 0], extent, sampling)
                        .unwrap(),
                )
                .unwrap()
        };
        let input = source();
        let required = input.retained_bytes() + std::mem::size_of::<[f32; 4]>();
        let mut control = EffectProcessorControl::uncancelled();
        let target = grid.layout(input.layout()).unwrap();
        let roi = target.raster().unwrap().0.full_frame_roi();
        let result = crate::timeline_composite::resample_supported_region(
            &input,
            target,
            roi,
            &mut |bytes| {
                assert_eq!(bytes, required);
                Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: bytes,
                    budget_bytes: bytes - 1,
                })
            },
            &mut control,
        );
        assert!(matches!(
            result,
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
        let frame = crate::timeline_composite::resample_supported_region(
            &input,
            target,
            roi,
            &mut |_| Ok(()),
            &mut control,
        )
        .unwrap();
        assert_eq!(target.raster().unwrap().1, [0, 0]);
        assert_eq!(frame.pixels(), &[[2., -0.25, 1., 0.5]]);
    }

    #[test]
    fn regridded_region_matches_full_picture_under_a_regional_budget() {
        let extent = EffectFrameExtent::new(6, 6);
        let origin = [-2, -1];
        let sampling = ImageSampling::new(
            SampleAspectRatio::new(2, 1).unwrap(),
            [Rational::new(1, 1); 2],
        )
        .unwrap();
        let source = || {
            let pixels = (0..36)
                .map(|i| [i as f32, -0.25, 2., if i % 3 == 0 { 0. } else { 0.5 }])
                .collect();
            let frame =
                EffectFloatFrame::from_pixels(extent, coverage(), sampling, pixels).unwrap();
            EffectFloatImage::from_frame(frame, origin)
                .unwrap()
                .with_support(
                    EffectImageSupport::rectangular_raster(
                        extent,
                        origin,
                        EffectFrameExtent::new(6, 4),
                        sampling,
                    )
                    .unwrap(),
                )
                .unwrap()
        };
        let grid = PictureGrid {
            scale: [Rational::new(1, 2), Rational::new(3, 4)],
            reference_height: 3,
        };
        let value = source();
        let target = grid.layout(value.layout()).unwrap();
        let (extent, origin) = target.raster().unwrap();
        let request = EffectProcessorInputRequest {
            time: mondrian_core::TimelineTime::new(-7, 24).unwrap(),
            frame_extent: extent,
            format: target.format(),
            sampling: target.sampling(),
            region: EffectProcessorInputRegion::PixelBounds { min: [-1, 0], max: [1, 3] },
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
        };
        let roi = request.region.pixel_roi(extent, origin).unwrap();
        assert_eq!([roi.x(), roi.y(), roi.width(), roi.height()], [0, 1, 2, 3]);
        let mut control = EffectProcessorControl::uncancelled();
        let sample = |roi, control: &mut EffectProcessorControl<'_>| {
            crate::timeline_composite::resample_supported_region(
                &value,
                target,
                roi,
                &mut |_| Ok(()),
                control,
            )
            .unwrap()
        };
        let full = sample(extent.full_frame_roi(), &mut control);
        let region = sample(roi, &mut control);
        let mut expected = Vec::new();
        for y in roi.y()..roi.y() + roi.height() {
            let first = (y * extent.width() + roi.x()) as usize;
            expected.extend_from_slice(&full.pixels()[first..first + roi.width() as usize]);
        }
        assert_eq!(region.pixels(), expected);

        let overlap = value.retained_bytes() + region.retained_bytes();
        assert!(overlap < value.retained_bytes() + full.retained_bytes());
        let mut grants = Vec::new();
        let prepared = grid
            .prepare_input(
                value,
                request,
                71,
                &mut |bytes| {
                    grants.push(bytes);
                    if bytes > overlap {
                        return Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                            required_bytes: bytes,
                            budget_bytes: overlap,
                        });
                    }
                    Ok(())
                },
                &mut control,
            )
            .unwrap();
        assert!(grants.contains(&overlap));
        let image = prepared.image().unwrap();
        assert_eq!(
            (image.extent, image.origin, image.roi),
            (extent, origin, roi)
        );
        assert_eq!(
            image.support,
            EffectProcessorInputSupport::Producer(target.support().unwrap())
        );

        let outside = EffectProcessorInputRequest {
            region: EffectProcessorInputRegion::PixelBounds { min: [9, 11], max: [10, 13] },
            ..request
        };
        let mut grants = Vec::new();
        let prepared = grid
            .prepare_input(
                source(),
                outside,
                71,
                &mut |n| {
                    grants.push(n);
                    Ok(())
                },
                &mut control,
            )
            .unwrap();
        assert_eq!(grants, [prepared.retained_source_bytes()]);
        let outside = prepared.image().unwrap();
        assert!(outside.roi.is_empty());
        assert_eq!(outside.support, image.support);
    }
}
