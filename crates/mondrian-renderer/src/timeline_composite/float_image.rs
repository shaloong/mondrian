//! Image publication at the original Clip/Transition placement boundary.
//! The value owns pixels only; execution, source clocks and grants stay with
//! FloatGraphExecution and its original caller.
use super::*;
use mondrian_effects::{
    EffectFloatFrame, EffectFloatFrameView, EffectFloatImage, EffectFloatImageOutput,
    EffectFloatImageRegion, EffectFrameExtent,
};

pub(super) enum FloatLayerInput<'a> {
    View(EffectFloatFrameView<'a>),
    Frame(EffectFloatFrame),
    Image(EffectFloatImageOutput),
}

impl FloatLayerInput<'_> {
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::View(_) => 0,
            Self::Frame(frame) => frame.retained_bytes(),
            Self::Image(image) => image.retained_bytes(),
        }
    }

    pub(super) fn is_canvas_aligned(&self, extent: EffectFrameExtent) -> bool {
        match self {
            Self::View(frame) => frame.extent() == extent,
            Self::Frame(frame) => frame.extent() == extent,
            Self::Image(image) => {
                if let EffectFloatImageOutput::Region(region) = image
                    && region.layout().raster() != Some((extent, [0, 0]))
                {
                    return false;
                }
                Raster::from_output(image)
                    .is_ok_and(|raster| raster.is_some_and(|raster| raster.is_full_frame(extent)))
            }
        }
    }
}

/// A short-lived read view of the sole value, including its addressed window.
/// `bounds` is inside `frame` by EffectFloatImageLayout's checked invariant.
struct Raster<'a> {
    frame: EffectFloatFrameView<'a>,
    origin: [i64; 2],
    bounds: [i64; 4],
}

impl<'a> Raster<'a> {
    fn from_output(
        image: &'a EffectFloatImageOutput,
    ) -> Result<Option<Self>, EffectFloatExecutionError> {
        match image {
            EffectFloatImageOutput::Complete(image) => Self::from_image(image),
            EffectFloatImageOutput::Region(region) => Self::from_region(region),
        }
    }

    fn from_region(
        region: &'a EffectFloatImageRegion,
    ) -> Result<Option<Self>, EffectFloatExecutionError> {
        let layout = region.layout();
        let support = layout.support().expect("validated regional output support");
        let Some(bounds) = support.raster_bounds()? else {
            return Ok(None);
        };
        let Some((frame, origin)) = region.image() else {
            // An empty crop of a nonempty image retains the producer's alpha representation.
            return Ok(Some(Self {
                frame: EffectFloatFrameView::new(
                    EffectFrameExtent::new(0, 0),
                    layout.format(),
                    layout.sampling(),
                    &[],
                ),
                origin: [0, 0],
                bounds: [0; 4],
            }));
        };
        let bounds = [
            bounds[0].max(origin[0]),
            bounds[1].max(origin[1]),
            bounds[2].min(origin[0] + i64::from(frame.width())),
            bounds[3].min(origin[1] + i64::from(frame.height())),
        ];
        Ok(Some(Self { frame: frame.view(), origin, bounds }))
    }

    fn full(frame: EffectFloatFrameView<'a>) -> Self {
        Self {
            frame,
            origin: [0, 0],
            bounds: [
                0,
                0,
                i64::from(frame.extent().width()),
                i64::from(frame.extent().height()),
            ],
        }
    }

    fn from_image(image: &'a EffectFloatImage) -> Result<Option<Self>, EffectFloatExecutionError> {
        let Some((frame, origin)) = image.image() else {
            return Ok(None);
        };
        let origin = origin.map(i64::from);
        let bounds = if let Some(support) = image.layout().support() {
            let Some(bounds) = support.raster_bounds()? else {
                return Ok(None);
            };
            bounds
        } else {
            [
                origin[0],
                origin[1],
                origin[0] + i64::from(frame.width()),
                origin[1] + i64::from(frame.height()),
            ]
        };
        Ok(Some(Self { frame: frame.view(), origin, bounds }))
    }

    fn is_full_frame(&self, extent: EffectFrameExtent) -> bool {
        !self.frame.pixels().is_empty()
            && self.origin == [0, 0]
            && self.frame.extent() == extent
            && self.bounds == [0, 0, i64::from(extent.width()), i64::from(extent.height())]
    }

    fn read(&self, x: i64, y: i64) -> [f32; 4] {
        if x < self.bounds[0] || y < self.bounds[1] || x >= self.bounds[2] || y >= self.bounds[3] {
            return [0.; 4];
        }
        self.frame.pixels()[(y - self.origin[1]) as usize * self.frame.extent().width() as usize
            + (x - self.origin[0]) as usize]
    }

    fn contains(&self, sx: f64, sy: f64) -> bool {
        sx >= self.bounds[0] as f64
            && sy >= self.bounds[1] as f64
            && sx < self.bounds[2] as f64
            && sy < self.bounds[3] as f64
    }

    fn sample(&self, sx: f64, sy: f64) -> [f32; 4] {
        if !self.contains(sx, sy) {
            return [0.; 4];
        }
        let ([tl, tr, bl, br], [fx, fy]) = self.bilinear_taps(sx, sy);
        interpolate_float_samples(tl, tr, bl, br, fx as f32, fy as f32)
    }

    fn sample_associated(&self, sx: f64, sy: f64, straight_output: bool) -> [f32; 4] {
        if !self.contains(sx, sy) {
            return [0.; 4];
        }
        let (taps, [fx, fy]) = self.bilinear_taps(sx, sy);
        let associated = self.frame.format().alpha().is_premultiplied();
        let mut result = [0.0; 4];
        for (tap, weight) in taps.into_iter().zip(bilinear_weights(fx, fy)) {
            let alpha = f64::from(tap[3]);
            let rgb_weight = if associated { weight } else { weight * alpha };
            for lane in 0..3 {
                result[lane] += f64::from(tap[lane]) * rgb_weight;
            }
            result[3] += alpha * weight;
        }
        if straight_output && result[3] > 0.0 {
            let alpha = result[3];
            for channel in &mut result[..3] {
                *channel /= alpha;
            }
        }
        result.map(|value| value as f32)
    }

    fn bilinear_taps(&self, sx: f64, sy: f64) -> ([[f32; 4]; 4], [f64; 2]) {
        // Pixel-corner coordinates and independently clamped taps, on the
        // producer's original signed plane. Callers decide exterior coverage.
        let [sx, sy] = [sx - 0.5, sy - 0.5];
        let [x0, y0] = [sx.floor() as i64, sy.floor() as i64];
        let clamp_x = |x: i64| x.clamp(self.bounds[0], self.bounds[2] - 1);
        let clamp_y = |y: i64| y.clamp(self.bounds[1], self.bounds[3] - 1);
        (
            [
                self.read(clamp_x(x0), clamp_y(y0)),
                self.read(clamp_x(x0 + 1), clamp_y(y0)),
                self.read(clamp_x(x0), clamp_y(y0 + 1)),
                self.read(clamp_x(x0 + 1), clamp_y(y0 + 1)),
            ],
            [sx - x0 as f64, sy - y0 as f64],
        )
    }
}

/// Sample the requested part of a projected image on its full target grid.
/// The source and the regional destination coexist under the caller's grant.
pub(crate) fn resample_supported_region(
    source: &EffectFloatImage,
    target: mondrian_effects::EffectFloatImageLayout,
    roi: mondrian_effects::EffectPixelRoi,
    admit: &mut dyn FnMut(usize) -> Result<(), mondrian_effects::EffectTemporalExecutionError>,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, mondrian_effects::EffectTemporalExecutionError> {
    use mondrian_effects::{EffectExecutionError, EffectTemporalExecutionError};
    let float_input = |error| EffectExecutionError::FloatInput { error: Box::new(error) };
    let checkpoint = |control: &mut mondrian_effects::EffectProcessorControl<'_>| -> Result<(), EffectTemporalExecutionError> {
        timeline_processor_checkpoint(control).map_err(|error| float_input(error).into())
    };
    checkpoint(control)?;
    let unavailable = |reason: String| EffectExecutionError::InputUnavailable { reason };
    let (extent, origin) = target
        .raster()
        .ok_or_else(|| unavailable("resampling requires a target raster".into()))?;
    if target.support().is_none()
        || roi.is_empty()
        || roi.x() > extent.width()
        || roi.width() > extent.width() - roi.x()
        || roi.y() > extent.height()
        || roi.height() > extent.height() - roi.y()
    {
        return Err(
            unavailable("resampling region must be inside the supported raster".into()).into(),
        );
    }
    let raster = Raster::from_image(source)
        .map_err(float_input)?
        .ok_or_else(|| unavailable("resampling requires a nonempty source image".into()))?;
    let source_sampling = raster.frame.sampling();
    let target_sampling = target.sampling();
    let from = source_sampling.render_scale().map(|value| value.to_f64());
    let to = target_sampling.render_scale().map(|value| value.to_f64());
    let ratio = [from[0] / to[0], from[1] / to[1]];
    let mut admit_target = |bytes: usize| {
        admit(
            source
                .retained_bytes()
                .checked_add(bytes)
                .ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)?,
        )
    };
    let extent = EffectFrameExtent::new(roi.width(), roi.height());
    let width = extent.width() as usize;
    let sample_count = width * extent.height() as usize;
    admit_target(sample_count * std::mem::size_of::<[f32; 4]>())?;
    let x0 = f64::from(origin[0]) + f64::from(roi.x());
    let y0 = f64::from(origin[1]) + f64::from(roi.y());
    let alpha = target.format().alpha();
    let samples = (0..sample_count).map(|index| {
        if index.is_multiple_of(256) {
            checkpoint(control)?;
        }
        let x = (x0 + (index % width) as f64 + 0.5) * ratio[0];
        let y = (y0 + (index / width) as f64 + 0.5) * ratio[1];
        // The destination encloses continuous support. Extend edge taps to
        // fill its partially covered border samples, including opaque inputs.
        let (taps, [fx, fy]) = raster.bilinear_taps(
            x.clamp(raster.bounds[0] as f64, raster.bounds[2] as f64),
            y.clamp(raster.bounds[1] as f64, raster.bounds[3] as f64),
        );
        filter_image_taps(taps, fx, fy, alpha).map_err(Into::into)
    });
    let frame = EffectFloatFrame::try_from_samples::<EffectTemporalExecutionError>(
        extent,
        target.format(),
        target_sampling,
        samples,
    )?;
    admit_target(frame.retained_bytes())?;
    checkpoint(control)?;
    Ok(frame)
}

fn bilinear_weights(fx: f64, fy: f64) -> [f64; 4] {
    [
        (1. - fx) * (1. - fy),
        fx * (1. - fy),
        (1. - fx) * fy,
        fx * fy,
    ]
}

fn filter_image_taps(
    taps: [[f32; 4]; 4],
    fx: f64,
    fy: f64,
    alpha: ColorFrameAlpha,
) -> Result<[f32; 4], mondrian_effects::EffectFloatFrameError> {
    use mondrian_effects::{EffectAlphaConversionFailure, EffectFloatFrameError};
    let weights = bilinear_weights(fx, fy);
    let mix = |lane| taps.iter().zip(weights).map(|(tap, w)| w * f64::from(tap[lane])).sum::<f64>();
    if alpha.is_premultiplied() || alpha == ColorFrameAlpha::Opaque {
        return Ok(std::array::from_fn(|lane| mix(lane) as f32));
    }
    let coverage = mix(3);
    let output_alpha = coverage as f32;
    let mut output = [0., 0., 0., output_alpha];
    for (lane, out) in output[..3].iter_mut().enumerate() {
        let associated = taps
            .iter()
            .zip(weights)
            .map(|(tap, w)| w * f64::from(tap[3]) * f64::from(tap[lane]))
            .sum::<f64>();
        if output_alpha == 0. {
            if associated as f32 != 0. {
                return Err(EffectFloatFrameError::AlphaConversion {
                    from: alpha,
                    to: alpha,
                    reason: EffectAlphaConversionFailure::ZeroAlphaEmission,
                });
            }
            // Straight storage may carry RGB through a fully transparent area.
            *out = mix(lane) as f32;
        } else {
            *out = (associated / coverage) as f32;
        }
    }
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn blend_layer(
    canvas: EffectFloatFrame,
    source: FloatLayerInput<'_>,
    opacity: f32,
    mode: BlendMode,
    transform: [f32; 6],
    seed: i64,
    cpu: &TimelineCpuVisualExecutionLease,
    execution: &mut FloatGraphExecution<'_, '_, '_>,
    live_bytes: usize,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<(EffectFloatFrame, CpuVisualKernelEvidence), EffectFloatExecutionError> {
    match source {
        FloatLayerInput::View(frame) => alpha_blend_typed_float_frame_layer(
            canvas, frame, opacity, mode, transform, seed, cpu, execution, live_bytes, control,
        ),
        FloatLayerInput::Frame(frame) => alpha_blend_typed_float_frame_layer(
            canvas,
            frame.view(),
            opacity,
            mode,
            transform,
            seed,
            cpu,
            execution,
            live_bytes,
            control,
        ),
        FloatLayerInput::Image(image) => blend_image(
            canvas, image, opacity, mode, transform, seed, cpu, execution, live_bytes, control,
        ),
    }
}

fn normalize_image(
    image: EffectFloatImage,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectFloatImage, EffectFloatExecutionError> {
    let layout = image.layout();
    let bounds = Raster::from_image(&image)?
        .expect("nonempty source checked before conversion")
        .bounds;
    let (mut frame, origin) = image.into_image().expect("nonempty source");
    let width = frame.width() as usize;
    for (i, value) in frame.pixels_mut().iter_mut().enumerate() {
        if i % 4096 == 0 {
            timeline_processor_checkpoint(control)?;
        }
        let x = i64::from(origin[0]) + (i % width) as i64;
        let y = i64::from(origin[1]) + (i / width) as i64;
        if x < bounds[0] || y < bounds[1] || x >= bounds[2] || y >= bounds[3] {
            *value = [0.; 4];
        }
    }
    // Move the owned output through the original exact coverage conversion;
    // neither padding nor a copied parallel raster becomes another authority.
    let frame = mondrian_effects::materialize_finite_coverage_controlled(
        frame,
        mondrian_effects::EffectAlphaConsumer::StraightCoverageOperation,
        &mut || timeline_processor_checkpoint(control),
    )?;
    let mut result = EffectFloatImage::from_frame(frame, origin)?;
    if let Some(support) = layout.support() {
        result = result.with_support(support)?;
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn blend_image(
    mut canvas: EffectFloatFrame,
    mut image: EffectFloatImageOutput,
    opacity: f32,
    mode: BlendMode,
    transform: [f32; 6],
    seed: i64,
    cpu: &TimelineCpuVisualExecutionLease,
    execution: &mut FloatGraphExecution<'_, '_, '_>,
    live_bytes: usize,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<(EffectFloatFrame, CpuVisualKernelEvidence), EffectFloatExecutionError> {
    execution.admit(live_bytes)?;
    timeline_processor_checkpoint(control)?;
    let complete_placement = match &image {
        EffectFloatImageOutput::Complete(_) => true,
        EffectFloatImageOutput::Region(region) => {
            // The consumer requested exactly the canvas on the original plane.
            // Clipped bounds are safe for point samples only.
            if transform != [1., 0., 0., 0., 1., 0.] || mode != BlendMode::Normal {
                return Err(EffectFloatExecutionError::CustomProcessor(
                    mondrian_effects::EffectExecutionError::InputUnavailable {
                        reason: "regional output must match its point-sampled composition".into(),
                    },
                ));
            }
            let layout = region.layout();
            if let Some((extent, [0, 0])) = layout.raster() {
                let support = layout.support().expect("validated regional output support");
                let full = Some([0, 0, i64::from(extent.width()), i64::from(extent.height())]);
                // Keep the original straight blend kernel when cropping only
                // trailing rows. Cropping columns may change scalar/SIMD
                // selection, so that case keeps the original scalar math.
                support.raster_bounds()? == full
                    && (region.image().is_some_and(|(frame, _)| frame.extent() == extent)
                        || (extent.width() <= canvas.width()
                            && is_normalized_straight_alpha(canvas.alpha())
                            && is_normalized_straight_alpha(layout.format().alpha())))
            } else {
                false
            }
        }
    };
    let raster = Raster::from_output(&image);
    if let Ok(Some(raster)) = &raster
        && complete_placement
        && opacity > 0.0
        && opacity <= 1.0
        && raster.frame.format().domain() == canvas.format().domain()
        && raster.frame.format().precision() == canvas.format().precision()
        && raster.is_full_frame(raster.frame.extent())
        && ((is_normalized_straight_alpha(canvas.alpha())
            && is_normalized_straight_alpha(raster.frame.format().alpha()))
            || (is_identity_transform(transform)
                && canvas.extent() == raster.frame.extent()
                && canvas.sampling() == raster.frame.sampling()))
    {
        return alpha_blend_typed_float_frame_layer(
            canvas,
            raster.frame,
            opacity,
            mode,
            transform,
            seed,
            cpu,
            execution,
            live_bytes,
            control,
        );
    }
    canvas
        .view()
        .validate_controlled(&mut || timeline_processor_checkpoint(control))?;
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(mondrian_effects::EffectFloatFrameError::InvalidOpacity.into());
    }
    let Some(raster) = raster? else {
        return Ok((canvas, CpuVisualKernelEvidence::default()));
    };
    raster
        .frame
        .validate_controlled(&mut || timeline_processor_checkpoint(control))?;
    if raster.frame.format().domain() != canvas.format().domain()
        || raster.frame.format().precision() != canvas.format().precision()
    {
        return Err(mondrian_effects::EffectFloatFrameError::FormatMismatch {
            expected: canvas.format(),
            actual: raster.frame.format(),
        }
        .into());
    }
    if opacity == 0. {
        return Ok((canvas, CpuVisualKernelEvidence::default()));
    }
    let Some(inv) = invert_affine(transform) else {
        return Ok((canvas, CpuVisualKernelEvidence::default()));
    };
    if mode != BlendMode::Normal {
        if !is_normalized_straight_alpha(raster.frame.format().alpha()) {
            let EffectFloatImageOutput::Complete(complete) = image else {
                unreachable!("regional placement is normal blending");
            };
            image = EffectFloatImageOutput::Complete(normalize_image(complete, control)?);
        }
        if !is_normalized_straight_alpha(canvas.alpha()) {
            canvas = mondrian_effects::materialize_finite_coverage_controlled(
                canvas,
                mondrian_effects::EffectAlphaConsumer::StraightCoverageOperation,
                &mut || timeline_processor_checkpoint(control),
            )?;
        }
    }
    let raster = Raster::from_output(&image)?.expect("conversion preserves support");
    let output = blend_raster_samples(canvas, raster, opacity, mode, inv, seed, control)?;
    Ok((output, CpuVisualKernelEvidence::default()))
}

pub(super) fn blend_full_frame_normal(
    canvas: EffectFloatFrame,
    source: EffectFloatFrameView<'_>,
    opacity: f32,
    transform: [f32; 6],
    seed: i64,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    let Some(inv) = invert_affine(transform) else {
        return Ok(canvas);
    };
    blend_raster_samples(
        canvas,
        Raster::full(source),
        opacity,
        BlendMode::Normal,
        inv,
        seed,
        control,
    )
}

fn blend_raster_samples(
    canvas: EffectFloatFrame,
    raster: Raster<'_>,
    opacity: f32,
    mode: BlendMode,
    inv: [f32; 6],
    seed: i64,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    let integral = inv[0] == 1.
        && inv[1] == 0.
        && inv[3] == 0.
        && inv[4] == 1.
        && inv[2].fract() == 0.
        && inv[5].fract() == 0.;
    let raster_alpha = raster.frame.format().alpha();
    // Filter the associated signal before compositing, including ordinary
    // straight coverage. A child raster's representation must not alter placement.
    let filter_associated = mode == BlendMode::Normal && !integral;
    let straight_output = filter_associated
        && is_normalized_straight_alpha(canvas.alpha())
        && is_normalized_straight_alpha(raster_alpha);
    let source_alpha = if straight_output {
        ColorFrameAlpha::StraightCoverage
    } else if filter_associated {
        if raster_alpha.is_coverage() {
            ColorFrameAlpha::PremultipliedCoverage
        } else {
            ColorFrameAlpha::PremultipliedFloat
        }
    } else if raster_alpha == ColorFrameAlpha::Opaque {
        // Opaque applies inside raster support, not to its transparent exterior.
        ColorFrameAlpha::StraightCoverage
    } else {
        raster_alpha
    };
    let (extent, format, sampling, mut pixels) = canvas.into_parts();
    let base_alpha = format.alpha();
    let width = extent.width();
    let matrix = inv.map(f64::from);
    let (mut column, mut row) = (0_u32, 0_u32);
    let alpha = mondrian_effects::blend_float_samples_controlled(
        &mut pixels,
        base_alpha,
        source_alpha,
        opacity,
        mode,
        |i| {
            // The compositor visits destination pixels in raster order.
            let (x, y) = (f64::from(column) + 0.5, f64::from(row) + 0.5);
            column += 1;
            if column == width {
                column = 0;
                row += 1;
            }
            let sx = matrix[0] * x + matrix[1] * y + matrix[2];
            let sy = matrix[3] * x + matrix[4] * y + matrix[5];
            let pixel = if integral {
                // i32 image origins/u32 extents are exact here, including at
                // coordinates where f32 cannot retain a half-pixel center.
                if raster.contains(sx, sy) {
                    raster.read(sx.floor() as i64, sy.floor() as i64)
                } else {
                    [0.; 4]
                }
            } else if filter_associated {
                raster.sample_associated(sx, sy, straight_output)
            } else {
                raster.sample(sx, sy)
            };
            (pixel, dither_seed(i as u32, seed))
        },
        &mut || timeline_processor_checkpoint(control),
    )?;
    EffectFloatFrame::from_pixels_controlled(
        extent,
        format.with_alpha(alpha),
        sampling,
        pixels,
        &mut || timeline_processor_checkpoint(control),
    )
}
