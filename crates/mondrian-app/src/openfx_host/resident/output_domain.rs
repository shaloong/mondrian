//! Effect support on the original resident instance; no allocated image bounds.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFxOutputDomain {
    canonical_rod: [f64; 4],
    pixel_rod: [i32; 4],
    alpha: mondrian_core::ColorFrameAlpha,
    sampling: mondrian_core::ImageSampling,
}

impl OpenFxOutputDomain {
    /// OFX canonical coordinates, X rightwards and Y upwards.
    pub const fn canonical_region(&self) -> [f64; 4] {
        self.canonical_rod
    }
    /// Enclosing pixel RoD on the requested sampling grid, in OFX coordinates.
    /// This is not the bounds/stride/origin of an allocated image buffer.
    pub const fn pixel_region(&self) -> [i32; 4] {
        self.pixel_rod
    }
    /// Actual output Clip Preferences association, retaining native Float alpha.
    pub const fn alpha(&self) -> mondrian_core::ColorFrameAlpha {
        self.alpha
    }
    /// Original sampling grid on which the pixel RoD was resolved.
    pub const fn sampling(&self) -> mondrian_core::ImageSampling {
        self.sampling
    }

    pub(super) fn from_native(
        domain: NativeOutputDomain,
        alpha: mondrian_core::ColorFrameAlpha,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<Self, OpenFxHostError> {
        let value = Self {
            canonical_rod: domain.canonical_rod,
            pixel_rod: domain.pixel_rod,
            alpha,
            sampling,
        };
        value.validate()?;
        Ok(value)
    }

    pub(super) fn validate(&self) -> Result<(), OpenFxHostError> {
        let domain = NativeOutputDomain {
            canonical_rod: self.canonical_rod,
            pixel_rod: self.pixel_rod,
        };
        let [sx, sy] = self.sampling.render_scale().map(|v| v.to_f64());
        // SAFETY: the local fixed POD is borrowed by a pure bounded function.
        // This is the producer's original inversion, without SDK/plugin actions,
        // another rounding algorithm, allocation or retained pointer.
        let valid_geometry = unsafe {
            mondrian_openfx_output_domain_matches_sampling(
                &domain,
                self.sampling.sample_aspect_ratio().to_f64(),
                sx,
                sy,
            )
        } == 1;
        if !matches!(
            self.alpha,
            mondrian_core::ColorFrameAlpha::StraightFloat
                | mondrian_core::ColorFrameAlpha::PremultipliedFloat
                | mondrian_core::ColorFrameAlpha::Opaque
        ) || !valid_geometry
        {
            return Err(unavailable("native output domain is invalid"));
        }
        Ok(())
    }
}

impl OpenFxFilterSession {
    /// Query this instance's output support and association without rendering its
    /// pixels. Source contexts take their actual entering image; named sources
    /// use the compiler-owned entry below. This does not promise image bounds.
    pub fn query_output_domain(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<OpenFxOutputDomain, OpenFxHostError> {
        let ranges: Option<&[OpenFxInputRange]> = self.input_layout.ports().map(|_| &[][..]);
        self.query_output_domain_with_owner(
            timing,
            parameters,
            input,
            sampling,
            ranges,
            None,
            mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            &mut source_input::ClosureOwner {
                observe: &mut |_| {
                    checkpoint()?;
                    Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                },
                memory: &mut |_| Ok(true),
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query_output_domain_with_owner(
        &mut self,
        timing: &OpenFxRenderTiming,
        parameters: &BTreeMap<String, OpenFxParameterBinding>,
        input: Option<&EffectFloatFrame>,
        sampling: mondrian_core::ImageSampling,
        ranges: Option<&[OpenFxInputRange]>,
        owner_deadline: Option<Instant>,
        gui: mondrian_effects::EffectProcessorGuiAdmission,
        owner: &mut dyn source_input::RenderOwner,
    ) -> Result<OpenFxOutputDomain, OpenFxHostError> {
        let outcome = self.invoke_frame_owned(
            timing,
            parameters,
            FrameRequest {
                extent: input.map_or_else(
                    || mondrian_effects::EffectFrameExtent::new(self.width, self.height),
                    EffectFloatFrame::extent,
                ),
                format: input.map_or(self.input_format, EffectFloatFrame::format),
                sampling,
                input: input.map(EffectFloatImageInput::Viewport),
                sources: &[],
                named_ranges: ranges,
            },
            owner_deadline,
            RenderObservation { owner, gui, probe: &mut () },
            FrameAction::OutputDomain,
            reserve_native_output,
        )?;
        match outcome {
            FrameOutcome::OutputDomain(domain) => Ok(domain),
            _ => Err(unavailable("domain query returned pixels")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio};

    fn sampling() -> ImageSampling {
        ImageSampling::new(
            SampleAspectRatio::new(2, 1).unwrap(),
            [Rational::new(1, 1); 2],
        )
        .unwrap()
    }

    fn domain() -> OpenFxOutputDomain {
        OpenFxOutputDomain::from_native(
            NativeOutputDomain {
                canonical_rod: [-2., -2., 10., 4.],
                pixel_rod: [-1, -2, 5, 4],
            },
            ColorFrameAlpha::PremultipliedFloat,
            sampling(),
        )
        .unwrap()
    }

    #[test]
    fn output_domain_wire_cannot_relabel_coverage_sampling_or_geometry() {
        let original = domain();
        let wire = serde_json::to_vec(&original).unwrap();
        let restored: OpenFxOutputDomain = serde_json::from_slice(&wire).unwrap();
        assert_eq!(restored, original);
        restored.validate().unwrap();
        for change in 0..4 {
            let mut invalid = original;
            match change {
                0 => invalid.alpha = ColorFrameAlpha::PremultipliedCoverage,
                1 => invalid.sampling = ImageSampling::UNIT_SQUARE,
                2 => invalid.canonical_rod[2] = 1e300,
                _ => invalid.pixel_rod[0] -= 1,
            }
            let wire = serde_json::to_vec(&invalid).unwrap();
            let decoded: OpenFxOutputDomain = serde_json::from_slice(&wire).unwrap();
            assert!(
                decoded.validate().is_err(),
                "wire must preserve the producer's actual grid/format"
            );
        }
    }

    #[test]
    fn output_domain_validation_keeps_adjacent_grid_edges_and_empty_support_distinct() {
        let mut adjacent = domain();
        adjacent.canonical_rod[0] = (-2.0_f64).next_down();
        assert!(
            adjacent.validate().is_err(),
            "a lower adjacent edge requires the next enclosing pixel"
        );
        adjacent.pixel_rod[0] -= 1;
        adjacent.validate().unwrap();
        let empty = OpenFxOutputDomain::from_native(
            NativeOutputDomain {
                canonical_rod: [0.5, 0.5, 0.5, 1.5],
                pixel_rod: [0; 4],
            },
            ColorFrameAlpha::Opaque,
            sampling(),
        )
        .unwrap();
        assert_eq!(empty.pixel_region(), [0; 4]);
        let mut invalid = empty;
        invalid.pixel_rod = [0, 0, 1, 1];
        assert!(
            invalid.validate().is_err(),
            "fractional empty support is not a one-pixel image"
        );
    }
}
