//! A raw child producer, before the enclosing Clip's prefix or placement.
use super::*;

impl TimelineCompositeInputSource {
    /// Carry the original deferred child and color boundary into a Clip input.
    /// Its physical child clock remains private to that work; the returned
    /// image is the raw value at the requesting parent Clip coordinate.
    pub fn into_raw_processor_input(
        self,
        time: mondrian_core::TimelineTime,
        frame_seed: i64,
        working_space: WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
    ) -> Result<mondrian_effects::PreparedEffectProcessorInput, EffectTemporalExecutionError> {
        let Self::Deferred {
            input: Some(input),
            color_context,
            prepared_temporal: false,
            ..
        } = &self
        else {
            return Err(unavailable(
                "raw Clip input requires unexecuted child source work",
            ));
        };
        let mut image = deferred_image(input)?;
        let scope_bytes = self.processor_input_plan().map_or(0, |_| {
            std::mem::size_of::<crate::PreparedTimelineClipInputPlan>()
                + 2 * std::mem::size_of::<usize>()
        });
        let retained_bytes = sum([self.producer_backing_bytes()?, scope_bytes])?;
        if color_context.working_color_space() != working_space {
            // The existing color planner allocates one stage. Its association law
            // remains authoritative; this adapter neither unassociates nor clamps.
            admit(sum([
                retained_bytes,
                std::mem::size_of::<RawClipInput>(),
                std::mem::size_of::<crate::RenderColorStage>(),
            ])?)?;
            let descriptor = crate::ColorFrameDescriptor {
                width: image.extent.width(),
                height: image.extent.height(),
                color_space: color_context.working_color_space().into(),
                domain: crate::ColorFrameDomain::Working,
                encoding: crate::ColorFrameEncoding::LinearFloat,
                residency: crate::ColorFrameResidency::Cpu,
                alpha: image.format.alpha(),
            };
            let output = crate::RenderColorStagePlanner::cpu_only()
                .plan_cpu_working_to_working(
                    descriptor,
                    working_space,
                    color_context.engine().clone(),
                )
                .map_err(|error| unavailable(error.to_string()))?
                .final_descriptor;
            image.format = scene_linear_float_format(output.alpha);
        }
        image.time = time;
        mondrian_effects::PreparedEffectProcessorInput::from_work(
            RawClipInput {
                source: self,
                image,
                frame_seed,
                working_space,
                retained_bytes,
            },
            admit,
        )
    }
}

struct RawClipInput {
    source: TimelineCompositeInputSource,
    image: EffectProcessorInputImage,
    frame_seed: i64,
    working_space: WorkingColorSpace,
    retained_bytes: usize,
}

impl EffectProcessorInputWork for RawClipInput {
    fn image(&self) -> EffectProcessorInputImage {
        self.image
    }

    fn retained_source_bytes(&self) -> usize {
        self.retained_bytes
    }

    fn execute(
        mut self: Box<Self>,
        resources: &mut EffectProcessorResources<'_>,
        held: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
        checkpoint(control)?;
        // Reuse the same child execution, color conversion, physical image
        // validation and ledger transfer as the original ordered compositor.
        materialize_deferred_sources(
            std::slice::from_mut(&mut self.source),
            self.working_space,
            &mut self.retained_bytes,
            resources,
            held,
            control,
        )?;
        let TimelineCompositeInputSource::Pixels { frame, .. } = self.source else {
            return Err(unavailable(
                "raw child did not materialize its declared pixels",
            ));
        };
        let descriptor = frame.descriptor();
        if descriptor.width != self.image.extent.width()
            || descriptor.height != self.image.extent.height()
            || descriptor.alpha != self.image.format.alpha()
            || descriptor.color_space.working() != Some(self.working_space)
            || frame.rgba_f32().sampling != self.image.sampling
        {
            return Err(unavailable("raw child changed its frozen working image"));
        }
        // materialize_deferred_sources creates this unique frame owner. Moving
        // it out preserves the original Vec/capacity rather than copying pixels.
        let frame = frame.into_rgba_f32();
        Ok(EffectFrameTileF32::new_with_format(
            self.image.time,
            self.image.extent,
            self.image.sampling,
            self.image.roi,
            self.frame_seed,
            self.image.format,
            frame.data,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::EffectFrameExtent;

    struct UnexecutedChild(EffectProcessorInputImage);

    impl EffectProcessorInputWork for UnexecutedChild {
        fn image(&self) -> EffectProcessorInputImage {
            self.0
        }
        fn retained_source_bytes(&self) -> usize {
            0
        }
        fn execute(
            self: Box<Self>,
            _: &mut EffectProcessorResources<'_>,
            _: usize,
            _: &mut EffectProcessorControl<'_>,
        ) -> Result<EffectFrameTileF32, EffectTemporalExecutionError> {
            panic!("source preparation must not execute child DSP")
        }
    }

    fn child() -> (TimelineCompositeInputSource, EffectProcessorInputImage) {
        let sequence = mondrian_timeline::Sequence::new("Raw child protocol");
        let extent = EffectFrameExtent::new(7, 3);
        let image = EffectProcessorInputImage {
            time: mondrian_core::TimelineTime::new(2, 3).unwrap(),
            extent,
            origin: [0, 0],
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            format: scene_linear_float_format(ColorFrameAlpha::PremultipliedFloat),
            support: mondrian_effects::EffectProcessorInputSupport::Raster,
            roi: extent.full_frame_roi(),
        };
        let source = TimelineCompositeInputSource::deferred(
            TimelineClipExecutionRef {
                sequence_id: sequence.id,
                sequence_revision: sequence.revision,
                clip_id: mondrian_core::ClipId::new(),
                clip_time: mondrian_core::TimelineTime::ZERO,
                endpoint: mondrian_core::timeline_data::TimelineClipEndpointContext::Ordinary,
            },
            mondrian_effects::PreparedEffectProcessorInput::from_work(
                UnexecutedChild(image),
                &mut |_| Ok(()),
            )
            .unwrap(),
            sequence
                .settings
                .root_program_color_context(&mondrian_core::ProjectColorEnvironment::default())
                .unwrap(),
            Resolution { width: extent.width(), height: extent.height() },
            [1., 0., 0., 0., 1., 0.],
            None,
            &mut |_| Ok(()),
        )
        .unwrap();
        (source, image)
    }

    #[test]
    fn raw_child_preparation_keeps_float_association_and_distinct_value_clock() {
        mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
        let (source, physical) = child();
        let retained = source.producer_backing_bytes().unwrap();
        let value_time = mondrian_core::TimelineTime::new(5, 7).unwrap();
        assert_ne!(value_time, physical.time);
        let space = match &source {
            TimelineCompositeInputSource::Deferred { color_context, .. } => {
                color_context.working_color_space()
            }
            _ => unreachable!(),
        };
        let input =
            source.into_raw_processor_input(value_time, 17, space, &mut |_| Ok(())).unwrap();
        assert_eq!(
            input.image(),
            Some(EffectProcessorInputImage { time: value_time, ..physical })
        );
        assert!(input.retained_source_bytes() > retained);
    }

    #[test]
    fn raw_child_preparation_obtains_admission_before_retaining_its_work() {
        mondrian_core::ensure_mondrian_default_ocio_loaded().unwrap();
        let (source, _) = child();
        let space = match &source {
            TimelineCompositeInputSource::Deferred { color_context, .. } => {
                color_context.working_color_space()
            }
            _ => unreachable!(),
        };
        let result = source.into_raw_processor_input(
            mondrian_core::TimelineTime::ZERO,
            17,
            space,
            &mut |bytes| {
                Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: bytes,
                    budget_bytes: 0,
                })
            },
        );
        assert!(matches!(
            result,
            Err(EffectTemporalExecutionError::WorkingSetBudgetExceeded { .. })
        ));
    }
}
