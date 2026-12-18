//! One actual processor invocation owns observation, budget and Source service.
use super::*;
use crate::openfx_host::{
    map_openfx_input_error, native_input_domain, native_source_y, source_geometry,
    OpenFxImageBackingAdmission, OpenFxInputClip, OpenFxInputGeometry, OpenFxInputPreparation,
    OpenFxInputRequest, OpenFxRenderObservation, OpenFxRenderOwner, OpenFxResolvedInput,
};
#[cfg(test)]
use mondrian_effects::EffectProcessorInputSupport;
use mondrian_effects::{
    EffectProcessorInputRequest, EffectProcessorQuestionState, ResolvedEffectProcessorInput,
};

pub(super) struct ProcessorRenderOwner<'a, 'bank, 'callback> {
    pub first_input_at: Option<std::time::Instant>,
    pub control: &'a mut EffectProcessorControl<'callback>,
    pub resources: &'a mut mondrian_effects::EffectProcessorResources<'bank>,
    pub memory_refusal: &'a mut Option<mondrian_effects::EffectProcessorTransientMemoryRefusal>,
    pub input_layout: &'a crate::openfx_host::OpenFxInputLayout,
    pub frame_extent: mondrian_effects::EffectFrameExtent,
    pub format: mondrian_effects::EffectValueFormat,
    pub sampling: mondrian_core::ImageSampling,
    pub author_frame_rate: mondrian_core::Rational,
    pub exact_render_time: Option<(f64, mondrian_core::TimelineTime)>,
    pub image_scratch: crate::openfx_host::OpenFxImageScratch,
    pub settled_curve_grant: usize,
    pub active_device_backing: usize,
    pub active_suite_backing: usize,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub opencl_output: Option<crate::openfx_host::OpenClOutputOffer>,
}

fn input_unavailable(reason: impl Into<String>) -> OpenFxHostError {
    OpenFxHostError::InputFailed(Box::new(
        mondrian_effects::EffectExecutionError::InputUnavailable { reason: reason.into() },
    ))
}

fn observation_error(
    error: impl std::fmt::Display,
    control: &EffectProcessorControl<'_>,
) -> OpenFxHostError {
    match control.stop_reason() {
        Some(EffectProcessorStopReason::DeadlineExpired) => OpenFxHostError::DeadlineExceeded,
        Some(EffectProcessorStopReason::Canceled | EffectProcessorStopReason::FrameReplaced) => {
            OpenFxHostError::Canceled
        }
        None => OpenFxHostError::Unavailable(error.to_string()),
    }
}

impl OpenFxRenderOwner for ProcessorRenderOwner<'_, '_, '_> {
    fn stop_reason(&self) -> Option<EffectProcessorStopReason> {
        self.control.stop_reason()
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn opencl_output(&self) -> Option<crate::openfx_host::OpenClOutputOffer> {
        self.opencl_output.clone()
    }

    fn callback_workers(&self) -> Option<u32> {
        Some(openfx_callback_workers(self.resources.parallelism()))
    }

    fn observe(
        &mut self,
        observation: OpenFxRenderObservation<'_>,
    ) -> Result<EffectProcessorQuestionState, OpenFxHostError> {
        match observation {
            OpenFxRenderObservation::Question(question) => self
                .control
                .observe_question(question)
                .map_err(|error| observation_error(error, self.control)),
            OpenFxRenderObservation::QuestionEnded(question) => {
                self.control.finish_question(question);
                Ok(EffectProcessorQuestionState::Unavailable)
            }
            OpenFxRenderObservation::Progress(progress) => {
                self.control
                    .observe_progress(progress)
                    .map_err(|error| observation_error(error, self.control))?;
                processor_checkpoint(self.control)?;
                Ok(EffectProcessorQuestionState::Unavailable)
            }
            OpenFxRenderObservation::Checkpoint => {
                processor_checkpoint(self.control)?;
                Ok(EffectProcessorQuestionState::Unavailable)
            }
        }
    }

    fn acquire_memory(&mut self, bytes: usize) -> Result<bool, OpenFxHostError> {
        match self.resources.acquire_transient(bytes) {
            Ok(()) => Ok(true),
            Err(refusal) => {
                *self.memory_refusal = Some(refusal);
                Ok(false)
            }
        }
    }

    fn meters_suite_memory(&self) -> bool {
        true
    }

    fn acquire_suite_growth(
        &mut self,
        growth: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        let total = self
            .active_suite_backing
            .checked_add(growth)
            .ok_or_else(|| input_unavailable("native suite backing overflows"))?;
        if self.resources.acquire_active_reusable_growth(growth, required_bytes).is_err() {
            return Ok(false);
        }
        self.active_suite_backing = total;
        Ok(true)
    }

    fn reusable_backing_limit(&self) -> usize {
        self.resources.reusable_backing_limit()
    }

    fn release_device_backing(&mut self, bytes: usize) -> Result<(), OpenFxHostError> {
        if bytes != self.active_device_backing {
            return Err(input_unavailable(
                "release disagrees with the charged OpenFX device backing",
            ));
        }
        self.resources.release_active_reusable_backing(bytes);
        self.active_device_backing = 0;
        Ok(())
    }

    fn image_scratch(&self) -> Option<crate::openfx_host::OpenFxImageScratch> {
        Some(self.image_scratch.clone())
    }

    fn binary_reference(&self) -> Option<std::sync::Arc<crate::openfx_adapter::BinaryReference>> {
        self.resources.shared_backing()
    }

    fn acquire_parameter_curves(
        &mut self,
        settled_bytes: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        if settled_bytes == 0 {
            return self.acquire_memory(required_bytes);
        }
        self.settled_curve_grant = settled_bytes;
        self.acquire_reusable_source(0, required_bytes)
    }

    fn acquire_reusable_source(
        &mut self,
        new_source_bytes: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        // The ledger admits total retention, including earlier loans made
        // during this same action. Only the proposed slot is not installed yet.
        let total_retained = self
            .image_scratch
            .retained_bytes()
            .checked_add(new_source_bytes)
            .and_then(|bytes| bytes.checked_add(self.settled_curve_grant))
            .and_then(|bytes| bytes.checked_add(self.active_device_backing))
            .and_then(|bytes| bytes.checked_add(self.active_suite_backing))
            .ok_or_else(|| input_unavailable("native backing retention overflows"))?;
        match self.resources.acquire_reusable_backing(total_retained, required_bytes) {
            Ok(()) => Ok(true),
            Err(refusal) => {
                *self.memory_refusal = Some(refusal);
                Ok(false)
            }
        }
    }

    fn acquire_image_output(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
    ) -> Result<bool, OpenFxHostError> {
        match self.resources.acquire_image_output(output_bytes, required_bytes) {
            Ok(()) => Ok(true),
            Err(refusal) => {
                *self.memory_refusal = Some(refusal);
                Ok(false)
            }
        }
    }

    fn acquire_reusable_image_output(
        &mut self,
        output_bytes: usize,
        required_bytes: usize,
        new_raster_bytes: usize,
        retained_device_bytes: usize,
    ) -> Result<OpenFxImageBackingAdmission, OpenFxHostError> {
        let total_retained = self
            .image_scratch
            .retained_bytes()
            .checked_add(self.settled_curve_grant)
            .and_then(|bytes| bytes.checked_add(new_raster_bytes))
            .and_then(|bytes| bytes.checked_add(retained_device_bytes))
            .and_then(|bytes| bytes.checked_add(self.active_suite_backing))
            .ok_or_else(|| input_unavailable("native backing retention overflows"))?;
        match self.resources.acquire_image_output_retaining_backing(
            output_bytes,
            required_bytes,
            total_retained,
        ) {
            Ok(true) => Ok(OpenFxImageBackingAdmission::Retained),
            Ok(false) => Ok(OpenFxImageBackingAdmission::Transient),
            Err(refusal) => {
                *self.memory_refusal = Some(refusal);
                Ok(OpenFxImageBackingAdmission::Refused)
            }
        }
    }

    fn allows_expired_retirement(&self) -> bool {
        true
    }

    fn resolves_input(&self) -> bool {
        if self.input_layout.has_source() {
            self.control.resolves_processor_input()
        } else {
            self.input_layout.named_input_count() != 0
                && self.control.resolves_named_processor_inputs()
        }
    }

    fn resolve_input(
        &mut self,
        request: OpenFxInputRequest,
    ) -> Result<OpenFxResolvedInput, OpenFxHostError> {
        // Exclude process startup and first native instance creation.
        if self.control.owns_native_viewer_actions() {
            self.first_input_at.get_or_insert_with(std::time::Instant::now);
        }
        let region = match request.region {
            None => mondrian_effects::EffectProcessorInputRegion::FullFrame,
            Some(bounds) => {
                if bounds.x1 >= bounds.x2 || bounds.y1 >= bounds.y2 {
                    return Err(input_unavailable(
                        "Source region is not a nonempty ordered rectangle",
                    ));
                }
                let y = |value| {
                    i32::try_from(i64::from(self.frame_extent.height()) - i64::from(value)).map_err(
                        |_| input_unavailable("Source region overflows raster coordinates"),
                    )
                };
                mondrian_effects::EffectProcessorInputRegion::PixelBounds {
                    min: [bounds.x1, y(bounds.y2)?],
                    max: [bounds.x2, y(bounds.y1)?],
                }
            }
        };
        let resolved = self.resolve_tile(request, region)?;
        let (tile, [x, y], support) = match resolved {
            ResolvedEffectProcessorInput::Image { tile, origin, support } => {
                (tile, origin, support)
            }
            ResolvedEffectProcessorInput::Absent { representation } => {
                let (format, sampling) =
                    representation.or(request.negotiated).unwrap_or((self.format, self.sampling));
                return OpenFxResolvedInput::absent(format, sampling);
            }
        };
        let extent = tile.frame_extent();
        let sampling = tile.sampling();
        let (rod, canonical_rod) = native_input_domain(
            extent,
            [x, y],
            sampling,
            support,
            self.frame_extent.height(),
        )?;
        let y = native_source_y(y, extent.height(), self.frame_extent.height())?;
        let roi = tile.roi();
        if request.region.is_none() && roi != extent.full_frame_roi() {
            return Err(input_unavailable(
                "processor input service returned a partial full-frame value",
            ));
        }
        let (x, y) = if request.region.is_some() {
            (
                i32::try_from(i64::from(x) + i64::from(roi.x()))
                    .map_err(|_| input_unavailable("Source payload X overflows"))?,
                i32::try_from(
                    i64::from(y) + i64::from(extent.height())
                        - i64::from(roi.y())
                        - i64::from(roi.height()),
                )
                .map_err(|_| input_unavailable("Source payload Y overflows"))?,
            )
        } else {
            (x, y)
        };
        OpenFxResolvedInput::from_graph_tile(tile, [x, y], rod, canonical_rod)
    }

    fn prepare_input(
        &mut self,
        request: OpenFxInputRequest,
    ) -> Result<OpenFxInputPreparation, OpenFxHostError> {
        let resolved = self.resolve_tile(
            request,
            mondrian_effects::EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] },
        )?;
        let (tile, [x, y], support) = match resolved {
            ResolvedEffectProcessorInput::Image { tile, origin, support } => {
                (tile, origin, support)
            }
            ResolvedEffectProcessorInput::Absent { representation } => {
                let (format, sampling) = representation.ok_or_else(|| {
                    input_unavailable("initial named absence has no original port representation")
                })?;
                return Ok(OpenFxInputPreparation::Metadata {
                    geometry: OpenFxInputGeometry {
                        time: request.time,
                        x: 0,
                        y: 0,
                        width: 0,
                        height: 0,
                        pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
                        canonical_rod: [0.; 4],
                    },
                    format,
                    sampling,
                });
            }
        };
        if !tile.roi().is_empty() || !tile.pixels().is_empty() {
            return Err(input_unavailable(
                "initial port metadata returned pixel coverage",
            ));
        }
        let extent = tile.frame_extent();
        Ok(OpenFxInputPreparation::Metadata {
            geometry: source_geometry(
                request.time,
                extent,
                [x, y],
                tile.sampling(),
                support,
                self.frame_extent.height(),
            )?,
            format: tile.format(),
            sampling: tile.sampling(),
        })
    }

    fn resolve_geometry(
        &mut self,
        request: OpenFxInputRequest,
    ) -> Result<OpenFxInputGeometry, OpenFxHostError> {
        let time = request.time;
        // An empty demand still resolves the source's actual time/geometry on
        // the existing service and bank. It allocates/copies no pixel coverage
        // and executes no upstream DSP; it is not a second geometry evaluator.
        let resolved = self.resolve_tile(
            request,
            mondrian_effects::EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [0, 0] },
        )?;
        let (tile, [x, y], support) = match resolved {
            ResolvedEffectProcessorInput::Image { tile, origin, support } => {
                (tile, origin, support)
            }
            ResolvedEffectProcessorInput::Absent { representation } => {
                let (_, sampling) =
                    representation.or(request.negotiated).unwrap_or((self.format, self.sampling));
                return Ok(OpenFxInputGeometry {
                    time,
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                    pixel_aspect_ratio: sampling.sample_aspect_ratio().to_f64(),
                    canonical_rod: [0.; 4],
                });
            }
        };
        let extent = tile.frame_extent();
        if !tile.roi().is_empty() || !tile.pixels().is_empty() {
            return Err(input_unavailable(
                "Source geometry resolution returned pixel coverage",
            ));
        }
        source_geometry(
            time,
            extent,
            [x, y],
            tile.sampling(),
            support,
            self.frame_extent.height(),
        )
    }
}

impl ProcessorRenderOwner<'_, '_, '_> {
    fn resolve_tile(
        &mut self,
        request: OpenFxInputRequest,
        region: mondrian_effects::EffectProcessorInputRegion,
    ) -> Result<ResolvedEffectProcessorInput, OpenFxHostError> {
        processor_checkpoint(self.control)?;
        if !request.clip.admitted_by(self.input_layout) || !self.resolves_input() {
            return Err(input_unavailable(
                "requested clip is not in this invocation's bound layout",
            ));
        }
        // The plugin can ask for the exact action coordinate without the
        // author's rational time being representable in the native double.
        let time = match self.exact_render_time {
            Some((frame, time)) if request.time == frame => time,
            _ => native_frame_time(request.time, self.author_frame_rate)?,
        };
        let (format, sampling) = request.negotiated.unwrap_or((self.format, self.sampling));
        if request.negotiated.is_some()
            && (request.clip == OpenFxInputClip::Source
                || format.domain() != self.format.domain()
                || format.precision() != self.format.precision()
                || sampling.render_scale() != self.sampling.render_scale())
        {
            return Err(input_unavailable(
                "named input request changed its negotiated domain, precision or render scale",
            ));
        }
        let demand = EffectProcessorInputRequest {
            time,
            frame_extent: self.frame_extent,
            region,
            format,
            sampling,
            deadline: request.deadline,
        };
        let resolved = match request.clip {
            OpenFxInputClip::Source => {
                self.resources
                    .resolve_input_f32(demand, request.held_native_bytes, self.control)
            }
            OpenFxInputClip::Named { slot } => self.resources.resolve_named_input_f32(
                slot,
                demand,
                request.held_native_bytes,
                self.control,
            ),
        }
        .map_err(map_openfx_input_error)?;
        processor_checkpoint(self.control)?;
        let (format, sampling) = match &resolved {
            ResolvedEffectProcessorInput::Image { tile, .. } => (tile.format(), tile.sampling()),
            ResolvedEffectProcessorInput::Absent { representation: Some(representation) } => {
                *representation
            }
            ResolvedEffectProcessorInput::Absent { representation: None } => {
                if matches!(request.clip, OpenFxInputClip::Named { .. })
                    && request.negotiated.is_none()
                {
                    return Err(input_unavailable(
                        "absent initial named input has no negotiated port representation",
                    ));
                }
                return Ok(resolved);
            }
        };
        if (request.clip == OpenFxInputClip::Source && format != self.format)
            || format.domain() != self.format.domain()
            || format.precision() != self.format.precision()
        {
            return Err(input_unavailable(
                "Source resolution changed the negotiated pixel format",
            ));
        }
        if (request.clip == OpenFxInputClip::Source && sampling != self.sampling)
            || sampling.render_scale() != self.sampling.render_scale()
        {
            return Err(input_unavailable(
                "Source resolution changed the negotiated sampling",
            ));
        }
        Ok(resolved)
    }
}

/// The current native Source occupies [0, reference_height) upwards, while
/// shared images address rows downwards. A temporal image may have another
/// height and signed origin. Convert its lower edge without moving its pixels;
/// FrameImage supplies the existing negative native row stride independently.
/// Interpret the actual native double exactly, then apply the original rational
/// frame period. No guessed microsecond grid or inverse projection of native fps.
pub(super) fn native_frame_time(
    value: f64,
    rate: mondrian_core::Rational,
) -> Result<mondrian_core::TimelineTime, OpenFxHostError> {
    let bad =
        || input_unavailable("native input time cannot be represented on the exact author clock");
    if !value.is_finite() || rate.num <= 0 || rate.den <= 0 {
        return Err(bad());
    }
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let mut mantissa = bits & ((1u64 << 52) - 1);
    if exponent != 0 {
        mantissa |= 1u64 << 52;
    }
    if mantissa == 0 {
        return Ok(mondrian_core::TimelineTime::ZERO);
    }
    let mut power = if exponent == 0 {
        -1074
    } else {
        exponent - 1023 - 52
    };
    let zeros = mantissa.trailing_zeros();
    mantissa >>= zeros;
    power += zeros as i32;
    let (numerator, denominator) = if power >= 0 {
        if power > 63 {
            return Err(bad());
        }
        (i128::from(mantissa) * (1i128 << power), 1i64)
    } else {
        if power < -62 {
            return Err(bad());
        }
        (i128::from(mantissa), 1i64 << -power)
    };
    let numerator = if value.is_sign_negative() {
        -numerator
    } else {
        numerator
    };
    let numerator = i64::try_from(numerator).map_err(|_| bad())?;
    let time = mondrian_core::TimelineTime::new(numerator, denominator).map_err(|_| bad())?;
    time.checked_scale(mondrian_core::TimeScale::new(rate.den, rate.num).map_err(|_| bad())?)
        .map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_y_preserves_actual_source_height_and_reference_raster() {
        for (raster_y, source_height, reference_height, expected) in [
            (0, 7, 7, 0),
            (-4, 3, 2, 3),
            (4, 1, 2, -3),
            (-1, 4, 2, -1),
            (-i32::MAX, 2, 2, i32::MAX),
        ] {
            assert_eq!(
                native_source_y(raster_y, source_height, reference_height).unwrap(),
                expected
            );
        }
        assert!(native_source_y(i32::MIN, 1, 2).is_err());
        assert!(native_source_y(i32::MAX, u32::MAX, 0).is_err());
    }

    #[test]
    fn producer_domain_keeps_tiny_support_separate_from_larger_storage() {
        use mondrian_effects::{EffectFrameExtent, EffectImageSupport};
        let continuous = [-0.0, 1e-300, 1.875, 1e-200];
        let support = EffectImageSupport::new(continuous, [0, 0, 2, 1], [0, 3]).unwrap();
        let (bounds, actual) = native_input_domain(
            EffectFrameExtent::new(4, 3),
            [-1, 1],
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectProcessorInputSupport::Producer(support),
            3,
        )
        .unwrap();
        assert_eq!([bounds.x1, bounds.y1, bounds.x2, bounds.y2], [0, 0, 2, 1]);
        assert_eq!(actual.map(f64::to_bits), continuous.map(f64::to_bits));
    }

    #[test]
    fn producer_domain_references_translate_with_actual_par_and_axis_scale() {
        use mondrian_effects::{EffectFrameExtent, EffectImageSupport};
        let sampling = mondrian_core::ImageSampling::new(
            mondrian_core::SampleAspectRatio::new(3, 2).unwrap(),
            [
                mondrian_core::Rational::new(1, 2),
                mondrian_core::Rational::new(2, 3),
            ],
        )
        .unwrap();
        let support =
            EffectImageSupport::new([-5.625, 4.6875, -0.375, 8.8125], [-2, 3, 0, 6], [4, 11])
                .unwrap();
        let geometry = source_geometry(
            -1.5,
            EffectFrameExtent::new(2, 3),
            [2, 5],
            sampling,
            EffectProcessorInputSupport::Producer(support),
            14,
        )
        .unwrap();
        assert_eq!(
            (geometry.x, geometry.y, geometry.width, geometry.height),
            (2, 6, 2, 3)
        );
        assert_eq!(geometry.canonical_rod, [6.375, 9.1875, 11.625, 13.3125]);
    }

    #[test]
    fn producer_empty_domain_preserves_exact_coordinates_without_raster_pixels() {
        use mondrian_effects::{EffectFrameExtent, EffectImageSupport};
        let continuous = [7.25, -5.5, 7.25, -3.25];
        let support = EffectImageSupport::new(continuous, [7, -6, 7, -3], [0, 2]).unwrap();
        let geometry = source_geometry(
            4.5,
            EffectFrameExtent::new(0, 0),
            [0, 0],
            mondrian_core::ImageSampling::UNIT_SQUARE,
            EffectProcessorInputSupport::Producer(support),
            2,
        )
        .unwrap();
        assert_eq!(
            (geometry.x, geometry.y, geometry.width, geometry.height),
            (7, -6, 0, 3)
        );
        assert_eq!(
            geometry.canonical_rod.map(f64::to_bits),
            continuous.map(f64::to_bits)
        );
    }

    #[test]
    fn producer_plane_refuses_grid_mismatch_overflow_and_nonempty_collapse() {
        use mondrian_effects::{EffectFrameExtent, EffectImageSupport};
        for (continuous, pixels, reference, height) in [
            ([0.125, 1e-300, 1.875, 1e-200], [0, 0, 2, 1], [0, 3], 5),
            ([-1., 0., 0., 1.], [-1, 0, 0, 1], [i64::MAX, 1], 1),
            ([0.125, 0.125, 1.875, 0.875], [0, 0, 3, 1], [0, 1], 1),
        ] {
            let support = EffectImageSupport::new(continuous, pixels, reference).unwrap();
            assert!(native_input_domain(
                EffectFrameExtent::new(3, 1),
                [0, 0],
                mondrian_core::ImageSampling::UNIT_SQUARE,
                EffectProcessorInputSupport::Producer(support),
                height
            )
            .is_err());
        }
    }

    #[test]
    fn native_time_uses_exact_double_and_original_rational_rate() {
        let rate = mondrian_core::Rational::new(24, 1);
        for (frame, n, d) in [
            (-1.5, -1, 16),
            (2.25, 3, 32),
            (-0.0, 0, 1),
            (0.1, 3602879701896397, 864691128455135232),
        ] {
            assert_eq!(
                native_frame_time(frame, rate).unwrap(),
                mondrian_core::TimelineTime::new(n, d).unwrap()
            );
        }
        assert_eq!(
            native_frame_time(6.0, mondrian_core::Rational::new(24000, 1001)).unwrap(),
            mondrian_core::TimelineTime::new(1001, 4000).unwrap()
        );
        for frame in [f64::NAN, f64::INFINITY, f64::MAX, f64::from_bits(1)] {
            assert!(native_frame_time(frame, rate).is_err());
        }
        assert!(native_frame_time(1.0, mondrian_core::Rational::new(0, 1)).is_err());
    }
}
