use crate::EncodedRgbaF32Frame;
use crate::{
    ColorFrameDescriptor, ColorFrameDomain, ColorFrameEncoding, ColorFrameResidency,
    ColorFrameSpace, CpuColorFrame, CpuEncodedColorFrame, CpuEncodedFloatColorFrame,
    LinearFloatSource, OcioGpuShaderCache, OcioGpuShaderError, OcioGpuShaderRequest,
    OcioGpuWgpuExecutionPlan,
};
use mondrian_core::{
    ocio_color_space_identity_name,
    types::{ColorEngine, ColorSpace},
    GpuLanguage, OcioColorSpaceIdentity, OcioCpuProcessorCacheDiagnostics, OcioCpuProcessorSession,
    OcioNamedColorSpaceTransform, WorkingColorSpace, WorkingRgbaF32Frame,
};
use std::sync::Arc;

/// Backend used to execute a render color transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderColorTransformBackend {
    /// CPU OCIO path via an explicit RGBA8 boundary.
    CpuOcioRgba8Boundary,
    /// CPU OCIO path operating directly on f32 data without u8 quantization.
    CpuOcioFloat,
    /// Planned OCIO GPU shader path before native wgpu upload/execution.
    OcioGpuShaderPlan,
}

/// Logical transform direction used for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderColorTransformDirection {
    /// Source/import encoded pixels entering timeline working space.
    InputToWorking,
    /// Timeline working pixels leaving to display/export.
    WorkingToOutput,
    /// GPU-resident color-managed intermediate used inside the render graph.
    Intermediate,
}

/// Diagnostics emitted by renderer color transform execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RenderColorTransformDiagnostics {
    /// Execution backend used.
    pub backend: RenderColorTransformBackend,
    /// Logical transform direction.
    pub direction: RenderColorTransformDirection,
    /// Input frame contract.
    pub input: ColorFrameDescriptor,
    /// Output frame contract.
    pub output: ColorFrameDescriptor,
    /// Number of pixels transformed.
    pub pixel_count: usize,
    /// Whether this execution crossed an RGBA8 CPU boundary.
    pub used_rgba8_boundary: bool,
}

/// Detailed result for source/import input transforms.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderInputTransformResult {
    /// Transformed working-space frame.
    pub frame: CpuColorFrame,
    /// Execution diagnostics.
    pub diagnostics: RenderColorTransformDiagnostics,
}

/// Detailed result for display/export output transforms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOutputTransformResult {
    /// Encoded boundary frame.
    pub frame: CpuEncodedColorFrame,
    /// Execution diagnostics.
    pub diagnostics: RenderColorTransformDiagnostics,
}

/// Result of a float output transform that bypasses RGBA8 quantization.
pub struct RenderOutputTransformFloatResult {
    /// Encoded float display/export frame with output transform applied.
    pub frame: CpuEncodedFloatColorFrame,
    /// Execution diagnostics.
    pub diagnostics: RenderColorTransformDiagnostics,
}

/// OCIO display/view pair used for viewer/display output transforms.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderOcioDisplayView {
    /// OCIO display name.
    pub display: String,
    /// OCIO view name under the display.
    pub view: String,
}

impl RenderOcioDisplayView {
    /// Build an explicit OCIO display/view pair.
    pub fn new(display: impl Into<String>, view: impl Into<String>) -> Self {
        Self { display: display.into(), view: view.into() }
    }
}

/// GPU color-transform planning options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderColorTransformGpuOptions {
    /// OCIO shader language to extract for the renderer backend.
    pub language: GpuLanguage,
    /// Desired residency for the planned output descriptor.
    pub output_residency: ColorFrameResidency,
}

impl Default for RenderColorTransformGpuOptions {
    fn default() -> Self {
        Self {
            language: GpuLanguage::Glsl4_0,
            output_residency: ColorFrameResidency::Gpu,
        }
    }
}

/// Renderer-side GPU planning result for a color-transform boundary.
#[derive(Debug, Clone)]
pub struct RenderColorTransformGpuPlan {
    /// Logical transform direction.
    pub direction: RenderColorTransformDirection,
    /// OCIO shader extraction request used for this plan.
    pub request: OcioGpuShaderRequest,
    /// Prepared native wgpu execution plan and its explicit blockers.
    pub wgpu: OcioGpuWgpuExecutionPlan,
    /// Descriptor-level diagnostics for the planned transform.
    pub diagnostics: RenderColorTransformDiagnostics,
    /// Whether the current source descriptor is CPU-resident and needs an upload node.
    pub requires_source_upload: bool,
    /// Whether the requested output descriptor is CPU-resident and needs a readback node.
    pub requires_output_readback: bool,
}

impl RenderColorTransformGpuPlan {
    /// Whether native wgpu execution can be scheduled without CPU upload/readback nodes.
    pub fn can_execute_in_place_on_gpu(&self) -> bool {
        self.wgpu.can_execute() && !self.requires_source_upload && !self.requires_output_readback
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum OutputAlphaPolicy {
    StraightCoverage,
    PreserveLinearAssociation,
    AssociatedOverBlack,
}

/// Color transform requested by a render graph boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderColorTransform {
    /// Destination color space.
    pub output_color_space: ColorSpace,
    /// Destination frame domain.
    pub output_domain: ColorFrameDomain,
    /// OCIO display/view pair for presentation transforms.
    pub display_view: Option<RenderOcioDisplayView>,
    /// Whether HDR/scene data should be tone-mapped for the destination.
    pub tone_map: bool,
    /// Color engine used to execute the transform.
    pub engine: ColorEngine,
    /// Execution backend selected for this transform.
    pub backend: RenderColorTransformBackend,
    pub(crate) output_alpha_policy: OutputAlphaPolicy,
}

/// Identity-to-identity transform used for a color-managed render-graph intermediate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderIntermediateColorTransform {
    /// Exact OCIO destination identity.
    pub output_identity: OcioColorSpaceIdentity,
    /// Semantic role carried by the intermediate frame.
    pub output_domain: ColorFrameDomain,
    /// Floating-point encoding produced by the transform.
    pub output_encoding: ColorFrameEncoding,
    /// Color engine used to resolve and execute the OCIO processor.
    pub engine: ColorEngine,
}

/// Typed intermediate stages for one prepared project OCIO conversion.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderNamedColorTransform {
    processor: Arc<OcioNamedColorSpaceTransform>,
    working_space: WorkingColorSpace,
}

impl RenderNamedColorTransform {
    /// Bind a named processor to the sequence's working-space boundary.
    pub fn new(processor: OcioNamedColorSpaceTransform, working_space: WorkingColorSpace) -> Self {
        Self { processor: Arc::new(processor), working_space }
    }

    /// Apply the prepared processor in place and return the produced frame descriptor.
    pub fn execute_cpu(
        &self,
        session: &mut OcioCpuProcessorSession,
        input: ColorFrameDescriptor,
        pixels: &mut [[f32; 4]],
    ) -> Result<ColorFrameDescriptor, RenderColorTransformError> {
        let output = self.output_descriptor(input)?;
        let fail = |reason: String| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                input,
                output,
                reason,
            )
        };
        if input.residency != ColorFrameResidency::Cpu || pixels.len() != input.pixel_count() {
            return Err(fail(
                "named OCIO CPU input does not match its frame descriptor".into(),
            ));
        }
        session
            .convert_named_float(&self.processor, pixels.as_flattened_mut())
            .map_err(fail)?;
        Ok(output)
    }

    fn output_descriptor(
        &self,
        input: ColorFrameDescriptor,
    ) -> Result<ColorFrameDescriptor, RenderColorTransformError> {
        require_straight_compatible_color_alpha(input)?;
        let (engine, src, dst) = self.processor.identity();
        let working_name = ocio_color_space_identity_name(self.working_space.into());
        if let ColorEngine::CustomOcio { identity } = engine
            && identity.working_space() != working_name
        {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                input,
                input,
                "named OCIO transform has a different pinned project working space",
            ));
        }
        let source_matches = match input.color_space {
            ColorFrameSpace::OcioNamed(identity) => {
                identity == crate::ocio_gpu::named_color_space_identity(&self.processor, src)
            }
            space => frame_space_identity(space)
                .is_some_and(|identity| ocio_color_space_identity_name(identity) == src),
        };
        if !source_matches
            || !input.has_coherent_space_domain()
            || !matches!(
                (input.domain, input.encoding),
                (ColorFrameDomain::Working, ColorFrameEncoding::LinearFloat)
                    | (
                        ColorFrameDomain::Source | ColorFrameDomain::Effect,
                        ColorFrameEncoding::LinearFloat | ColorFrameEncoding::EncodedFloat
                    )
                    | (ColorFrameDomain::Effect, ColorFrameEncoding::OcioFloat)
            )
        {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                input,
                input,
                format!("named OCIO input does not carry '{src}' Float32 RGB"),
            ));
        }
        let (color_space, domain, encoding) = if dst == working_name {
            (
                self.working_space.into(),
                ColorFrameDomain::Working,
                ColorFrameEncoding::LinearFloat,
            )
        } else {
            (
                ColorFrameSpace::OcioNamed(crate::ocio_gpu::named_color_space_identity(
                    &self.processor,
                    dst,
                )),
                ColorFrameDomain::Effect,
                ColorFrameEncoding::OcioFloat,
            )
        };
        Ok(ColorFrameDescriptor { color_space, domain, encoding, ..input })
    }
}

/// Preview-only colorimetric adaptation from Program Output to the local monitor.
///
/// This stage never contains a rendering/view transform. It may only convert
/// between display-referred identities in the same SDR or HDR dynamic-range
/// class, ensuring monitor selection cannot change the program rendering.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderMonitorAdaptation {
    program_output_color_space: ColorSpace,
    monitor_color_space: ColorSpace,
    engine: ColorEngine,
}

impl RenderMonitorAdaptation {
    /// Build a fail-closed Program Output to monitor colorimetric adaptation.
    pub fn new(
        program_output_color_space: ColorSpace,
        monitor_color_space: ColorSpace,
        engine: ColorEngine,
    ) -> Result<Self, RenderMonitorAdaptationError> {
        if !program_output_color_space.is_display_referred() {
            return Err(RenderMonitorAdaptationError::UnsupportedProgramOutput {
                color_space: program_output_color_space,
            });
        }
        if !monitor_color_space.is_display_referred() {
            return Err(RenderMonitorAdaptationError::UnsupportedMonitorOutput {
                color_space: monitor_color_space,
            });
        }
        if program_output_color_space.is_hdr() != monitor_color_space.is_hdr() {
            return Err(RenderMonitorAdaptationError::DynamicRangeClassMismatch {
                program_output: program_output_color_space,
                monitor_output: monitor_color_space,
            });
        }
        Ok(Self {
            program_output_color_space,
            monitor_color_space,
            engine,
        })
    }

    /// Program Output identity expected at the adaptation input.
    pub const fn program_output_color_space(&self) -> ColorSpace {
        self.program_output_color_space
    }

    /// Local monitor identity produced by the adaptation.
    pub const fn monitor_color_space(&self) -> ColorSpace {
        self.monitor_color_space
    }

    /// Whether the monitor differs from Program Output and needs one OCIO pass.
    pub fn requires_pass(&self) -> bool {
        self.program_output_color_space != self.monitor_color_space
    }

    /// Build the stock-OCIO identity transform for a required adaptation pass.
    ///
    /// `None` is an intentional zero-pass route when both identities match.
    pub fn gpu_transform(&self) -> Option<RenderIntermediateColorTransform> {
        self.requires_pass().then(|| RenderIntermediateColorTransform {
            output_identity: OcioColorSpaceIdentity::Color(self.monitor_color_space),
            output_domain: ColorFrameDomain::Display,
            output_encoding: ColorFrameEncoding::EncodedFloat,
            engine: self.engine.clone(),
        })
    }
}

/// Invalid monitor-adaptation contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RenderMonitorAdaptationError {
    /// Program Output must already be display-referred.
    #[error("Program Output {color_space:?} is not display-referred")]
    UnsupportedProgramOutput {
        /// Rejected Program Output identity.
        color_space: ColorSpace,
    },
    /// A monitor target must be display-referred.
    #[error("monitor output {color_space:?} is not display-referred")]
    UnsupportedMonitorOutput {
        /// Rejected monitor identity.
        color_space: ColorSpace,
    },
    /// Tone/dynamic-range mapping belongs in an explicit rendering policy.
    #[error(
        "monitor adaptation cannot change dynamic-range class from {program_output:?} to {monitor_output:?}"
    )]
    DynamicRangeClassMismatch {
        /// Program Output identity.
        program_output: ColorSpace,
        /// Requested monitor identity.
        monitor_output: ColorSpace,
    },
}

/// Paired OCIO GPU transforms surrounding one effect processing domain.
#[derive(Debug, Clone)]
pub struct RenderEffectColorDomainGpuPlan {
    /// Working-to-processing transform, absent for scene-linear effects.
    pub to_processing: Option<RenderColorTransformGpuPlan>,
    /// Processing-to-working transform, absent for scene-linear effects.
    pub to_working: Option<RenderColorTransformGpuPlan>,
}

/// Planner that resolves effect-domain semantics into renderer-owned OCIO passes.
pub struct RenderEffectColorDomainGpuPlanner<'a> {
    color: RenderColorTransformGpuPlanner<'a>,
}

impl<'a> RenderEffectColorDomainGpuPlanner<'a> {
    /// Create an effect-domain planner over the shared OCIO shader cache.
    pub fn new(cache: &'a mut OcioGpuShaderCache, options: RenderColorTransformGpuOptions) -> Self {
        Self {
            color: RenderColorTransformGpuPlanner::new(cache, options),
        }
    }

    /// Plan a no-transfer GPU round trip around an effect's declared domain.
    pub fn plan(
        &mut self,
        input: ColorFrameDescriptor,
        domain: mondrian_effects::EffectColorDomain,
        engine: ColorEngine,
    ) -> Result<RenderEffectColorDomainGpuPlan, RenderEffectColorDomainGpuPlanError> {
        let working = match (
            input.domain,
            input.color_space,
            input.encoding,
            input.residency,
        ) {
            (
                ColorFrameDomain::Working,
                ColorFrameSpace::Working(working),
                ColorFrameEncoding::LinearFloat,
                ColorFrameResidency::Gpu,
            ) => working,
            _ => {
                return Err(RenderEffectColorDomainGpuPlanError::InvalidWorkingInput {
                    descriptor: input,
                });
            }
        };
        let (output_identity, output_encoding) = match domain {
            mondrian_effects::EffectColorDomain::SceneLinearRgb => {
                return Ok(RenderEffectColorDomainGpuPlan {
                    to_processing: None,
                    to_working: None,
                });
            }
            mondrian_effects::EffectColorDomain::LogPerceptualRgb { color_space }
            | mondrian_effects::EffectColorDomain::DisplayEncodedRgb { color_space } => (
                OcioColorSpaceIdentity::Color(color_space),
                ColorFrameEncoding::EncodedFloat,
            ),
            mondrian_effects::EffectColorDomain::DisplayLinearRgb { color_space } => (
                OcioColorSpaceIdentity::Color(color_space),
                ColorFrameEncoding::LinearFloat,
            ),
            mondrian_effects::EffectColorDomain::Data
            | mondrian_effects::EffectColorDomain::AlphaMask => {
                return Err(RenderEffectColorDomainGpuPlanError::NonRgbDomain { domain });
            }
        };
        let to_processing = self.color.plan_identity_transform(
            input,
            &RenderIntermediateColorTransform {
                output_identity,
                output_domain: ColorFrameDomain::Effect,
                output_encoding,
                engine: engine.clone(),
            },
        )?;
        let to_working = self.color.plan_identity_transform(
            to_processing.diagnostics.output,
            &RenderIntermediateColorTransform {
                output_identity: OcioColorSpaceIdentity::Working(working),
                output_domain: ColorFrameDomain::Working,
                output_encoding: ColorFrameEncoding::LinearFloat,
                engine,
            },
        )?;
        Ok(RenderEffectColorDomainGpuPlan {
            to_processing: Some(to_processing),
            to_working: Some(to_working),
        })
    }
}

/// Error returned when an effect domain cannot become a GPU OCIO pass pair.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RenderEffectColorDomainGpuPlanError {
    /// The route must begin with a GPU-resident linear working frame.
    #[error("effect GPU color route requires a GPU linear working frame, got {descriptor:?}")]
    InvalidWorkingInput {
        /// Invalid input contract.
        descriptor: ColorFrameDescriptor,
    },
    /// Data and alpha are not color-convertible RGB domains.
    #[error("effect GPU color route cannot convert non-RGB domain {domain:?}")]
    NonRgbDomain {
        /// Non-convertible domain.
        domain: mondrian_effects::EffectColorDomain,
    },
    /// One of the stock-OCIO transforms could not be planned.
    #[error(transparent)]
    ColorTransform(#[from] RenderColorTransformError),
}

/// Input transform requested by a decode/source boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderInputTransform {
    /// Timeline working color space.
    pub working_color_space: WorkingColorSpace,
    /// Whether input HDR/scene data should be tone-mapped while entering working space.
    pub tone_map: bool,
    /// Color engine used to execute the input transform.
    pub engine: ColorEngine,
    /// Execution backend selected for this transform.
    pub backend: RenderColorTransformBackend,
}

impl RenderInputTransform {
    /// Build a source/import -> timeline working-space transform.
    pub fn to_working(
        working_color_space: WorkingColorSpace,
        tone_map: bool,
        engine: ColorEngine,
    ) -> Self {
        Self {
            working_color_space,
            tone_map,
            engine,
            backend: RenderColorTransformBackend::CpuOcioRgba8Boundary,
        }
    }

    /// Build a source/import -> timeline working-space transform that must be
    /// planned and executed by the native OCIO GPU path.
    pub fn to_working_gpu(
        working_color_space: WorkingColorSpace,
        tone_map: bool,
        engine: ColorEngine,
    ) -> Self {
        Self {
            working_color_space,
            tone_map,
            engine,
            backend: RenderColorTransformBackend::OcioGpuShaderPlan,
        }
    }

    pub(crate) fn preserves_associated_linear_source(&self, space: ColorFrameSpace) -> bool {
        // Use the exact processor selected by the Float source stage. Association
        // commutes only with finite zero-offset RGB matrices and unchanged Alpha.
        frame_space_identity(space).is_some_and(|source| {
            mondrian_core::ocio::ocio_processor_preserves_linear_rgb_association(
                &self.engine,
                source,
                self.working_color_space.into(),
            )
            .unwrap_or(false)
        })
    }

    pub(crate) fn validate_input_alpha(
        &self,
        input: ColorFrameDescriptor,
    ) -> Result<(), RenderColorTransformError> {
        if input.alpha.is_premultiplied()
            && input.encoding == ColorFrameEncoding::LinearFloat
            && self.preserves_associated_linear_source(input.color_space)
        {
            return Ok(());
        }
        require_straight_compatible_color_alpha(input)
    }
}

impl RenderColorTransform {
    /// Build a display/presentation transform.
    pub fn display(output_color_space: ColorSpace, tone_map: bool, engine: ColorEngine) -> Self {
        Self {
            output_color_space,
            output_domain: ColorFrameDomain::Display,
            display_view: None,
            tone_map,
            engine,
            backend: RenderColorTransformBackend::CpuOcioRgba8Boundary,
            output_alpha_policy: OutputAlphaPolicy::StraightCoverage,
        }
    }

    /// Build an export/delivery transform.
    pub fn export(output_color_space: ColorSpace, tone_map: bool, engine: ColorEngine) -> Self {
        Self {
            output_color_space,
            output_domain: ColorFrameDomain::Export,
            display_view: None,
            tone_map,
            engine,
            backend: RenderColorTransformBackend::CpuOcioRgba8Boundary,
            output_alpha_policy: OutputAlphaPolicy::StraightCoverage,
        }
    }

    /// Build an export/delivery transform through an explicit OCIO
    /// display/view pair.
    ///
    /// Unlike [`Self::display_view`] which targets preview presentation
    /// (`Display` domain), this targets encoded export delivery (`Export`
    /// domain). The OCIO display/view transform (which carries tone mapping)
    /// is applied identically; only the diagnostic domain differs.
    pub fn delivery_view(
        output_color_space: ColorSpace,
        display: impl Into<String>,
        view: impl Into<String>,
        tone_map: bool,
        engine: ColorEngine,
    ) -> Self {
        Self {
            output_color_space,
            output_domain: ColorFrameDomain::Export,
            display_view: Some(RenderOcioDisplayView::new(display, view)),
            tone_map,
            engine,
            backend: RenderColorTransformBackend::CpuOcioRgba8Boundary,
            output_alpha_policy: OutputAlphaPolicy::StraightCoverage,
        }
    }

    /// Build a display transform through an explicit OCIO display/view pair.
    pub fn display_view(
        output_color_space: ColorSpace,
        display: impl Into<String>,
        view: impl Into<String>,
        tone_map: bool,
        engine: ColorEngine,
    ) -> Self {
        Self {
            output_color_space,
            output_domain: ColorFrameDomain::Display,
            display_view: Some(RenderOcioDisplayView::new(display, view)),
            tone_map,
            engine,
            backend: RenderColorTransformBackend::CpuOcioRgba8Boundary,
            output_alpha_policy: OutputAlphaPolicy::StraightCoverage,
        }
    }

    pub(crate) fn float_output_alpha(&self, input: ColorFrameDescriptor) -> crate::ColorFrameAlpha {
        if self.output_alpha_policy == OutputAlphaPolicy::AssociatedOverBlack
            && input.alpha.is_premultiplied()
        {
            return crate::ColorFrameAlpha::Opaque;
        }
        // Resolve the same OCIO graph used for pixel execution. A zero-offset
        // RGB matrix commutes with association and also carries zero-coverage light.
        if self.output_alpha_policy == OutputAlphaPolicy::PreserveLinearAssociation
            && input.alpha != coverage_output_alpha(input)
            && input.encoding == ColorFrameEncoding::LinearFloat
            && self.display_view.is_none()
            && !self.tone_map
            && self.output_color_space.is_scene_linear()
            && input.color_space.working().is_some_and(|working| {
                mondrian_core::ocio::ocio_processor_preserves_linear_rgb_association(
                    &self.engine,
                    working.into(),
                    self.output_color_space.into(),
                )
                .unwrap_or(false)
            })
        {
            input.alpha
        } else {
            coverage_output_alpha(input)
        }
    }

    /// An associated Float image can cross this GPU boundary only when the
    /// delivery requests its original association and the exact resolved
    /// processor preserves linear RGB association and alpha.
    pub(crate) fn gpu_output_alpha(
        &self,
        input: ColorFrameDescriptor,
        encoding: ColorFrameEncoding,
    ) -> Result<crate::ColorFrameAlpha, RenderColorTransformError> {
        if encoding == ColorFrameEncoding::EncodedFloat
            && self.output_alpha_policy == OutputAlphaPolicy::PreserveLinearAssociation
            && self.float_output_alpha(input) == input.alpha
        {
            return Ok(input.alpha);
        }
        require_straight_compatible_color_alpha(input)?;
        Ok(input.alpha)
    }
}

pub(crate) fn coverage_output_alpha(input: ColorFrameDescriptor) -> crate::ColorFrameAlpha {
    if input.alpha == crate::ColorFrameAlpha::Opaque {
        input.alpha
    } else {
        crate::ColorFrameAlpha::StraightCoverage
    }
}

/// Shared CPU/GPU working-space association decision for nested color
/// boundaries. An identity or a proven zero-offset RGB matrix with unchanged
/// alpha carries the original complete Float value through the conversion.
pub(crate) fn working_conversion_output_alpha(
    input: ColorFrameDescriptor,
    destination: WorkingColorSpace,
    engine: &ColorEngine,
) -> crate::ColorFrameAlpha {
    let coverage = coverage_output_alpha(input);
    if coverage == input.alpha {
        return input.alpha;
    }
    if input.encoding == ColorFrameEncoding::LinearFloat
        && input.color_space.working().is_some_and(|source| {
            source == destination
                || mondrian_core::ocio::ocio_processor_preserves_linear_rgb_association(
                    engine,
                    source.into(),
                    destination.into(),
                )
                .unwrap_or(false)
        })
    {
        input.alpha
    } else {
        coverage
    }
}

/// Owner-scoped OCIO CPU execution resources for one renderer worker or job.
///
/// The immutable parent processor graph may be process-shared. Each mutable CPU
/// execution handle and its dynamic-property state belongs to the Preview,
/// Export, Thumbnail, or other concrete execution owner. This Session is
/// deliberately not `Send`; create and use it on the thread that owns the
/// surrounding execution Session.
pub struct RenderCpuColorExecutionSession {
    ocio_processors: OcioCpuProcessorSession,
    pub(crate) input_workers: Option<(crate::TimelineCpuVisualExecutionLease, usize)>,
}

impl Default for RenderCpuColorExecutionSession {
    fn default() -> Self {
        Self::new(32)
    }
}

impl RenderCpuColorExecutionSession {
    /// Create a Session with a processor-resource-unit limit.
    ///
    /// Zero disables owner CPU-handle retention while preserving exactly the
    /// same transform semantics and shared immutable parent-graph reuse.
    pub fn new(processor_capacity: usize) -> Self {
        Self {
            ocio_processors: OcioCpuProcessorSession::new(processor_capacity),
            input_workers: None,
        }
    }

    /// Apply a new processor residency limit and release existing processors.
    pub fn reconfigure(&mut self, processor_capacity: usize) {
        self.ocio_processors.reconfigure(processor_capacity);
    }

    /// Release every retained processor owned by this Session.
    pub fn clear(&mut self) {
        self.ocio_processors.clear();
    }

    /// Return bounded processor reuse and residency evidence.
    pub fn diagnostics(&self) -> OcioCpuProcessorCacheDiagnostics {
        self.ocio_processors.diagnostics()
    }

    pub(crate) fn convert_identity_float_for_renderer(
        &mut self,
        engine: &ColorEngine,
        data: &mut [f32],
        src: OcioColorSpaceIdentity,
        dst: OcioColorSpaceIdentity,
    ) -> Result<(), String> {
        if matches!(src, OcioColorSpaceIdentity::Color(_))
            && matches!(dst, OcioColorSpaceIdentity::Working(_))
            && let Some((workers, lanes)) = &self.input_workers
        {
            return workers.convert_source_color(
                *lanes,
                &mut self.ocio_processors,
                engine,
                data,
                src,
                dst,
            );
        }
        self.ocio_processors.convert_identity_float(engine, data, src, dst)
    }

    fn display_transform_identity_float(
        &mut self,
        engine: &ColorEngine,
        data: &mut [f32],
        src: OcioColorSpaceIdentity,
        display: &str,
        view: &str,
    ) -> Result<(), String> {
        self.ocio_processors
            .display_transform_identity_float(engine, data, src, display, view)
    }
}

/// Execute renderer color transforms for CPU-resident frames.
pub struct CpuColorTransformExecutor;

impl CpuColorTransformExecutor {
    /// Convert a complete CPU working value through the shared OCIO Session.
    ///
    /// The one output allocation retains the actual association whenever the
    /// selected processor has a proven linear RGB/alpha contract. Other
    /// transforms require representable normalized independent RGB.
    pub fn working_to_working_with_session(
        frame: &CpuColorFrame,
        destination: WorkingColorSpace,
        engine: &ColorEngine,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Working {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        let source = descriptor.color_space.working().ok_or(
            RenderColorTransformError::UnsupportedWorkingIdentity {
                identity: descriptor.color_space,
            },
        )?;
        let extent = mondrian_effects::EffectFrameExtent::new(descriptor.width, descriptor.height);
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            descriptor.alpha,
        );
        let output = mondrian_effects::EffectFloatFrame::from_pixels(
            extent,
            format,
            frame.rgba_f32().sampling,
            frame.rgba_f32().data.clone(),
        )?;
        let output_alpha = working_conversion_output_alpha(descriptor, destination, engine);
        let mut output = if output_alpha == descriptor.alpha {
            output
        } else {
            mondrian_effects::materialize_straight_coverage(
                output,
                mondrian_effects::EffectAlphaConsumer::ColorDomainTransition,
            )?
        };
        let output_descriptor = ColorFrameDescriptor {
            color_space: destination.into(),
            alpha: output.alpha(),
            ..descriptor
        };
        session
            .convert_identity_float_for_renderer(
                engine,
                output.pixels_mut().as_flattened_mut(),
                OcioColorSpaceIdentity::Working(source),
                OcioColorSpaceIdentity::Working(destination),
            )
            .map_err(|reason| {
                RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::Intermediate,
                    descriptor,
                    output_descriptor,
                    reason,
                )
            })?;
        output.validate()?;
        let output_frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: frame.rgba_f32().sampling,
            width: descriptor.width,
            height: descriptor.height,
            alpha: output.alpha(),
            data: output.into_parts().3,
            color_space: destination,
        });
        Ok(RenderInputTransformResult {
            frame: output_frame,
            diagnostics: RenderColorTransformDiagnostics {
                backend: RenderColorTransformBackend::CpuOcioFloat,
                direction: RenderColorTransformDirection::Intermediate,
                input: descriptor,
                output: output_descriptor,
                pixel_count: descriptor.pixel_count(),
                used_rgba8_boundary: false,
            },
        })
    }

    /// Apply a source/import transform from transfer-encoded float samples.
    pub fn input_encoded_float_to_working(
        frame: &CpuEncodedFloatColorFrame,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::input_encoded_float_to_working_with_session(frame, transform, sampling, &mut session)
    }

    /// Apply an encoded-float input transform through an explicit execution Session.
    pub fn input_encoded_float_to_working_with_session(
        frame: &CpuEncodedFloatColorFrame,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Source {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        require_straight_compatible_color_alpha(descriptor)?;
        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: transform.working_color_space.into(),
            domain: ColorFrameDomain::Working,
            encoding: ColorFrameEncoding::LinearFloat,
            residency: ColorFrameResidency::Cpu,
            alpha: descriptor.alpha,
        };
        if descriptor.encoding != ColorFrameEncoding::EncodedFloat {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::InputToWorking,
                descriptor,
                output_descriptor,
                "encoded-float source must have EncodedFloat encoding",
            ));
        }
        let source = descriptor.color_space.color().ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::InputToWorking,
                descriptor,
                output_descriptor,
                "encoded-float input is missing an encoded color-space identity",
            )
        })?;

        let mut pixels = mondrian_effects::EffectFloatFrame::from_pixels(
            mondrian_effects::EffectFrameExtent::new(descriptor.width, descriptor.height),
            mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::DisplayEncodedRgb { color_space: source },
                descriptor.alpha,
            ),
            sampling,
            frame.rgba_f32().data.clone(),
        )?;
        session
            .convert_identity_float_for_renderer(
                &transform.engine,
                pixels.pixels_mut().as_flattened_mut(),
                OcioColorSpaceIdentity::Color(source),
                OcioColorSpaceIdentity::Working(transform.working_color_space),
            )
            .map_err(|reason| {
                RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    reason,
                )
            })?;

        // Core checks finite output and leaves alpha/extent unchanged.
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling,
            width: descriptor.width,
            height: descriptor.height,
            alpha: pixels.alpha(),
            data: pixels.into_parts().3,
            color_space: transform.working_color_space,
        });
        let diagnostics = RenderColorTransformDiagnostics {
            backend: transform.backend,
            direction: RenderColorTransformDirection::InputToWorking,
            input: descriptor,
            output: output_descriptor,
            pixel_count: descriptor.width as usize * descriptor.height as usize,
            used_rgba8_boundary: false,
        };
        Ok(RenderInputTransformResult { frame, diagnostics })
    }

    /// Apply a source/import transform from a linear float source and return
    /// frame plus execution diagnostics. This bypasses the RGBA8 quantization
    /// path entirely.
    pub fn input_to_working_float(
        frame: &LinearFloatSource,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::input_to_working_float_with_session(frame, transform, sampling, &mut session)
    }

    /// Apply a source/import float transform through an explicit execution Session.
    pub fn input_to_working_float_with_session(
        frame: &LinearFloatSource,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Source {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        transform.validate_input_alpha(descriptor)?;
        if descriptor.encoding != ColorFrameEncoding::LinearFloat {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::InputToWorking,
                descriptor,
                ColorFrameDescriptor {
                    width: descriptor.width,
                    height: descriptor.height,
                    color_space: transform.working_color_space.into(),
                    domain: ColorFrameDomain::Working,
                    encoding: ColorFrameEncoding::LinearFloat,
                    residency: ColorFrameResidency::Cpu,
                    alpha: descriptor.alpha,
                },
                "LinearFloatSource must have LinearFloat encoding",
            ));
        }

        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: transform.working_color_space.into(),
            domain: ColorFrameDomain::Working,
            encoding: ColorFrameEncoding::LinearFloat,
            residency: ColorFrameResidency::Cpu,
            alpha: descriptor.alpha,
        };

        let source_identity = match descriptor.color_space {
            ColorFrameSpace::Color(source) => OcioColorSpaceIdentity::Color(source),
            ColorFrameSpace::Working(source) => OcioColorSpaceIdentity::Working(source),
            ColorFrameSpace::Device(_) => {
                return Err(RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    "linear source frame cannot carry a monitor-device identity",
                ));
            }
            ColorFrameSpace::NonColorData => {
                return Err(RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    "non-color data cannot enter an input color transform",
                ));
            }
            ColorFrameSpace::OcioNamed(_) => {
                return Err(RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    "named OCIO intermediate requires its prepared return transform",
                ));
            }
        };
        let (samples, remainder) = frame.data().as_chunks::<4>();
        if !remainder.is_empty() {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::InputToWorking,
                descriptor,
                output_descriptor,
                "linear Float source storage contains an incomplete RGBA sample",
            ));
        }
        let mut pixels = mondrian_effects::EffectFloatFrameView::new(
            mondrian_effects::EffectFrameExtent::new(descriptor.width, descriptor.height),
            mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                descriptor.alpha,
            ),
            sampling,
            samples,
        )
        .to_owned()?;
        session
            .convert_identity_float_for_renderer(
                &transform.engine,
                pixels.pixels_mut().as_flattened_mut(),
                source_identity,
                transform.working_color_space.into(),
            )
            .map_err(|reason| {
                RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    reason,
                )
            })?;

        // The complete staging raster is the sole output allocation.
        // Core checks finite output and preserves its alpha/extent.
        let frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling,
            width: descriptor.width,
            height: descriptor.height,
            alpha: pixels.alpha(),
            data: pixels.into_parts().3,
            color_space: transform.working_color_space,
        });
        let diagnostics = RenderColorTransformDiagnostics {
            backend: transform.backend,
            direction: RenderColorTransformDirection::InputToWorking,
            input: descriptor,
            output: output_descriptor,
            pixel_count: descriptor.width as usize * descriptor.height as usize,
            used_rgba8_boundary: false,
        };

        Ok(RenderInputTransformResult { frame, diagnostics })
    }

    /// Apply a source/import transform and return frame plus execution diagnostics.
    pub fn input_to_working(
        frame: &CpuEncodedColorFrame,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::input_to_working_with_session(frame, transform, sampling, &mut session)
    }

    /// Apply a source/import transform through an explicit execution Session.
    pub fn input_to_working_with_session(
        frame: &CpuEncodedColorFrame,
        transform: &RenderInputTransform,
        sampling: mondrian_core::ImageSampling,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderInputTransformResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Source {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        require_straight_compatible_color_alpha(descriptor)?;
        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: transform.working_color_space.into(),
            domain: ColorFrameDomain::Working,
            encoding: ColorFrameEncoding::LinearFloat,
            residency: ColorFrameResidency::Cpu,
            alpha: descriptor.alpha,
        };

        let source = descriptor.color_space.color().ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::InputToWorking,
                descriptor,
                output_descriptor,
                "encoded input frame is missing an encoded color-space identity",
            )
        })?;
        let mut pixels: Vec<[f32; 4]> = frame
            .rgba()
            .chunks_exact(4)
            .map(|pixel| {
                [
                    f32::from(pixel[0]) / 255.0,
                    f32::from(pixel[1]) / 255.0,
                    f32::from(pixel[2]) / 255.0,
                    f32::from(pixel[3]) / 255.0,
                ]
            })
            .collect();
        session
            .convert_identity_float_for_renderer(
                &transform.engine,
                pixels.as_flattened_mut(),
                OcioColorSpaceIdentity::Color(source),
                OcioColorSpaceIdentity::Working(transform.working_color_space),
            )
            .map_err(|reason| {
                RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::InputToWorking,
                    descriptor,
                    output_descriptor,
                    reason,
                )
            })?;

        let mut frame = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: descriptor.width,
            height: descriptor.height,
            data: pixels,
            color_space: transform.working_color_space,
        });
        frame.set_alpha_contract(descriptor.alpha);
        let diagnostics = RenderColorTransformDiagnostics {
            backend: transform.backend,
            direction: RenderColorTransformDirection::InputToWorking,
            input: descriptor,
            output: output_descriptor,
            pixel_count: descriptor.width as usize * descriptor.height as usize,
            used_rgba8_boundary: true,
        };

        Ok(RenderInputTransformResult { frame, diagnostics })
    }

    /// Apply a render color transform and return frame plus execution diagnostics.
    pub fn transform(
        frame: &CpuColorFrame,
        transform: &RenderColorTransform,
    ) -> Result<RenderOutputTransformResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::transform_with_session(frame, transform, &mut session)
    }

    /// Apply a working-to-output transform through an explicit execution Session.
    pub fn transform_with_session(
        frame: &CpuColorFrame,
        transform: &RenderColorTransform,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderOutputTransformResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Working {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        let encoded_float = Self::transform_float_with_session(frame, transform, session)?;
        let output_alpha = encoded_float.frame.descriptor().alpha;
        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: transform.output_color_space.into(),
            domain: transform.output_domain,
            encoding: ColorFrameEncoding::EncodedRgba8,
            residency: ColorFrameResidency::Cpu,
            alpha: output_alpha,
        };

        let rgba =
            mondrian_core::rgba8_quantization::quantize_rgba8(&encoded_float.frame.rgba_f32().data);

        let mut frame = CpuEncodedColorFrame::rgba8(
            descriptor.width,
            descriptor.height,
            transform.output_color_space,
            transform.output_domain,
            rgba,
        );
        frame.set_alpha_contract(output_alpha);
        let diagnostics = RenderColorTransformDiagnostics {
            backend: transform.backend,
            direction: RenderColorTransformDirection::WorkingToOutput,
            input: descriptor,
            output: output_descriptor,
            pixel_count: descriptor.width as usize * descriptor.height as usize,
            used_rgba8_boundary: true,
        };

        Ok(RenderOutputTransformResult { frame, diagnostics })
    }

    /// Apply a working -> output transform on f32 data without u8
    /// quantization. Returns an encoded float boundary frame with the output
    /// transform applied.
    ///
    /// This is the precision-preserving alternative to [`Self::transform`].
    /// The caller can then use the frame for GPU upload or further processing
    /// without an intermediate u8 round-trip.
    pub fn transform_float(
        frame: &CpuColorFrame,
        transform: &RenderColorTransform,
    ) -> Result<RenderOutputTransformFloatResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::transform_float_with_session(frame, transform, &mut session)
    }

    /// Apply a float working-to-output transform through an explicit execution Session.
    pub fn transform_float_with_session(
        frame: &CpuColorFrame,
        transform: &RenderColorTransform,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderOutputTransformFloatResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        if descriptor.domain != ColorFrameDomain::Working {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        // Encode into one typed allocation with the association chosen by the output stage.
        let extent = mondrian_effects::EffectFrameExtent::new(descriptor.width, descriptor.height);
        let format = mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            descriptor.alpha,
        );
        let output = mondrian_effects::EffectFloatFrame::from_pixels(
            extent,
            format,
            frame.rgba_f32().sampling,
            frame.rgba_f32().data.clone(),
        )?;
        let output_alpha = transform.float_output_alpha(descriptor);
        let mut output = if output_alpha == descriptor.alpha {
            output
        } else if transform.output_alpha_policy == OutputAlphaPolicy::AssociatedOverBlack
            && descriptor.alpha.is_premultiplied()
        {
            // Stored associated RGB is the exact signal over black. Reuse
            // the validated output allocation and resolve only its alpha.
            let (extent, format, sampling, mut pixels) = output.into_parts();
            for pixel in &mut pixels {
                pixel[3] = 1.0;
            }
            mondrian_effects::EffectFloatFrame::from_pixels(
                extent,
                format.with_alpha(output_alpha),
                sampling,
                pixels,
            )?
        } else {
            mondrian_effects::materialize_straight_coverage(
                output,
                mondrian_effects::EffectAlphaConsumer::OutputEncoding,
            )?
        };

        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: transform.output_color_space.into(),
            domain: transform.output_domain,
            encoding: ColorFrameEncoding::EncodedFloat,
            residency: ColorFrameResidency::Cpu,
            alpha: output_alpha,
        };

        // Clone once into the owned output payload, then expose that contiguous
        // array storage to OCIO. Flattening into Vec<f32> and repacking into a
        // second Vec<[f32; 4]> doubled full-frame allocation/copy traffic on
        // every Preview and Export output boundary.
        let flat = output.pixels_mut().as_flattened_mut();
        let working = descriptor.color_space.working().ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::WorkingToOutput,
                descriptor,
                output_descriptor,
                "working frame is missing a working-space identity",
            )
        })?;
        if let Some(display_view) = &transform.display_view {
            session
                .display_transform_identity_float(
                    &transform.engine,
                    flat,
                    working.into(),
                    &display_view.display,
                    &display_view.view,
                )
                .map_err(|reason| {
                    RenderColorTransformError::execution_failed(
                        RenderColorTransformDirection::WorkingToOutput,
                        descriptor,
                        output_descriptor,
                        reason,
                    )
                })?;
        } else {
            session
                .convert_identity_float_for_renderer(
                    &transform.engine,
                    flat,
                    working.into(),
                    transform.output_color_space.into(),
                )
                .map_err(|reason| {
                    RenderColorTransformError::execution_failed(
                        RenderColorTransformDirection::WorkingToOutput,
                        descriptor,
                        output_descriptor,
                        reason,
                    )
                })?;
        }

        output.validate()?;
        let mut out_frame = CpuEncodedFloatColorFrame::new(
            EncodedRgbaF32Frame {
                width: descriptor.width,
                height: descriptor.height,
                data: output.into_parts().3,
                color_space: transform.output_color_space,
            },
            transform.output_domain,
        );
        out_frame.set_alpha_contract(output_alpha);
        let diagnostics = RenderColorTransformDiagnostics {
            backend: RenderColorTransformBackend::CpuOcioFloat,
            direction: RenderColorTransformDirection::WorkingToOutput,
            input: descriptor,
            output: output_descriptor,
            pixel_count: descriptor.width as usize * descriptor.height as usize,
            used_rgba8_boundary: false,
        };

        Ok(RenderOutputTransformFloatResult { frame: out_frame, diagnostics })
    }

    /// Apply a preview-only Program Output to monitor colorimetric transform on
    /// encoded float data without introducing an RGBA8 boundary.
    pub fn monitor_adaptation_float(
        frame: &CpuEncodedFloatColorFrame,
        adaptation: &RenderMonitorAdaptation,
    ) -> Result<RenderOutputTransformFloatResult, RenderColorTransformError> {
        let mut session = RenderCpuColorExecutionSession::new(0);
        Self::monitor_adaptation_float_with_session(frame, adaptation, &mut session)
    }

    /// Apply preview monitor adaptation through an explicit execution Session.
    pub fn monitor_adaptation_float_with_session(
        frame: &CpuEncodedFloatColorFrame,
        adaptation: &RenderMonitorAdaptation,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderOutputTransformFloatResult, RenderColorTransformError> {
        Self::monitor_adaptation_float_owned_with_session(frame.clone(), adaptation, session)
    }

    /// Consume an encoded Program Output frame and apply monitor adaptation
    /// in its uniquely owned pixel buffer whenever possible.
    ///
    /// Presentation-only callers that do not need to retain Program Output
    /// pixels use this route to avoid allocating a second full-frame float
    /// raster. The borrowed Interface above retains its value semantics by
    /// cloning the shared wrapper before delegating here.
    pub fn monitor_adaptation_float_owned_with_session(
        frame: CpuEncodedFloatColorFrame,
        adaptation: &RenderMonitorAdaptation,
        session: &mut RenderCpuColorExecutionSession,
    ) -> Result<RenderOutputTransformFloatResult, RenderColorTransformError> {
        let descriptor = frame.descriptor();
        require_straight_compatible_color_alpha(descriptor)?;
        let output_descriptor = ColorFrameDescriptor {
            width: descriptor.width,
            height: descriptor.height,
            color_space: adaptation.monitor_color_space.into(),
            domain: ColorFrameDomain::Display,
            encoding: ColorFrameEncoding::EncodedFloat,
            residency: ColorFrameResidency::Cpu,
            alpha: descriptor.alpha,
        };
        if !matches!(
            descriptor.domain,
            ColorFrameDomain::Display | ColorFrameDomain::Export
        ) {
            return Err(RenderColorTransformError::UnsupportedInputDomain {
                domain: descriptor.domain,
            });
        }
        if descriptor.encoding != ColorFrameEncoding::EncodedFloat {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                descriptor,
                output_descriptor,
                "CPU monitor adaptation requires encoded-float input",
            ));
        }
        let source = descriptor.color_space.color().ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                descriptor,
                output_descriptor,
                "CPU monitor adaptation input has no encoded color identity",
            )
        })?;
        if source != adaptation.program_output_color_space {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                descriptor,
                output_descriptor,
                format!(
                    "Program Output {source:?} does not match monitor adaptation input {:?}",
                    adaptation.program_output_color_space
                ),
            ));
        }

        let mut encoded = frame.into_rgba_f32();
        let extent = mondrian_effects::EffectFrameExtent::new(descriptor.width, descriptor.height);
        mondrian_effects::validate_float32_frame_storage(extent, descriptor.alpha, &encoded.data)?;
        session
            .convert_identity_float_for_renderer(
                &adaptation.engine,
                encoded.data.as_flattened_mut(),
                OcioColorSpaceIdentity::Color(source),
                OcioColorSpaceIdentity::Color(adaptation.monitor_color_space),
            )
            .map_err(|reason| {
                RenderColorTransformError::execution_failed(
                    RenderColorTransformDirection::Intermediate,
                    descriptor,
                    output_descriptor,
                    reason,
                )
            })?;
        mondrian_effects::validate_float32_frame_storage(extent, descriptor.alpha, &encoded.data)?;
        // The encoded signal boundary preserves the original alpha contract.
        let mut frame = CpuEncodedFloatColorFrame::new(
            EncodedRgbaF32Frame {
                width: descriptor.width,
                height: descriptor.height,
                data: encoded.data,
                color_space: adaptation.monitor_color_space,
            },
            ColorFrameDomain::Display,
        );
        frame.set_alpha_contract(descriptor.alpha);
        Ok(RenderOutputTransformFloatResult {
            frame,
            diagnostics: RenderColorTransformDiagnostics {
                backend: RenderColorTransformBackend::CpuOcioFloat,
                direction: RenderColorTransformDirection::Intermediate,
                input: descriptor,
                output: output_descriptor,
                pixel_count: descriptor.pixel_count(),
                used_rgba8_boundary: false,
            },
        })
    }
}

#[cfg(test)]
fn flatten_rgba_f32_pixels(pixels: &[[f32; 4]]) -> Vec<f32> {
    let mut flat = Vec::with_capacity(pixels.len().saturating_mul(4));
    for pixel in pixels {
        flat.extend_from_slice(pixel);
    }
    flat
}

/// One semantic contract shared by planning and cache inspection.
pub(crate) fn input_to_working_gpu_contract(
    input: ColorFrameDescriptor,
    transform: &RenderInputTransform,
    options: RenderColorTransformGpuOptions,
) -> Result<(ColorFrameDescriptor, OcioGpuShaderRequest), RenderColorTransformError> {
    if input.domain != ColorFrameDomain::Source {
        return Err(RenderColorTransformError::UnsupportedInputDomain { domain: input.domain });
    }
    transform.validate_input_alpha(input)?;

    let output = ColorFrameDescriptor {
        width: input.width,
        height: input.height,
        color_space: transform.working_color_space.into(),
        domain: ColorFrameDomain::Working,
        encoding: ColorFrameEncoding::LinearFloat,
        residency: options.output_residency,
        alpha: input.alpha,
    };
    let working = transform.working_color_space;
    let source = input.color_space.color().ok_or_else(|| {
        RenderColorTransformError::execution_failed(
            RenderColorTransformDirection::InputToWorking,
            input,
            output,
            "GPU input frame is missing an external color-space identity",
        )
    })?;
    let request = OcioGpuShaderRequest::ColorSpace {
        engine: transform.engine.clone(),
        src: OcioColorSpaceIdentity::Color(source),
        dst: OcioColorSpaceIdentity::Working(working),
        language: options.language,
    };
    Ok((output, request))
}

pub struct RenderColorTransformGpuPlanner<'a> {
    cache: &'a mut OcioGpuShaderCache,
    options: RenderColorTransformGpuOptions,
}

impl<'a> RenderColorTransformGpuPlanner<'a> {
    /// Create a planner backed by the shared renderer OCIO GPU shader cache.
    pub fn new(cache: &'a mut OcioGpuShaderCache, options: RenderColorTransformGpuOptions) -> Self {
        Self { cache, options }
    }

    /// Plan source/import -> timeline working-space GPU execution.
    pub fn plan_input_to_working(
        &mut self,
        input: ColorFrameDescriptor,
        transform: &RenderInputTransform,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        let (output, request) = input_to_working_gpu_contract(input, transform, self.options)?;
        self.plan(
            RenderColorTransformDirection::InputToWorking,
            input,
            output,
            request,
        )
    }

    /// Plan timeline working-space -> display/export GPU execution.
    pub fn plan_output_transform(
        &mut self,
        input: ColorFrameDescriptor,
        transform: &RenderColorTransform,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        self.plan_output_transform_with_encoding(input, transform, ColorFrameEncoding::EncodedRgba8)
    }

    /// Plan GPU output while explicitly retaining the destination sample encoding.
    pub fn plan_output_transform_with_encoding(
        &mut self,
        input: ColorFrameDescriptor,
        transform: &RenderColorTransform,
        output_encoding: ColorFrameEncoding,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        if input.domain != ColorFrameDomain::Working {
            return Err(RenderColorTransformError::UnsupportedInputDomain { domain: input.domain });
        }
        let output_alpha = transform.gpu_output_alpha(input, output_encoding)?;

        let output = ColorFrameDescriptor {
            width: input.width,
            height: input.height,
            color_space: transform.output_color_space.into(),
            domain: transform.output_domain,
            encoding: output_encoding,
            residency: self.options.output_residency,
            alpha: output_alpha,
        };
        let working = input.color_space.working().ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::WorkingToOutput,
                input,
                output,
                "GPU output frame is missing a working-space identity",
            )
        })?;
        let request = if let Some(display_view) = &transform.display_view {
            OcioGpuShaderRequest::DisplayView {
                engine: transform.engine.clone(),
                src: OcioColorSpaceIdentity::Working(working),
                display: display_view.display.clone(),
                view: display_view.view.clone(),
                language: self.options.language,
            }
        } else {
            OcioGpuShaderRequest::ColorSpace {
                engine: transform.engine.clone(),
                src: OcioColorSpaceIdentity::Working(working),
                dst: OcioColorSpaceIdentity::Color(transform.output_color_space),
                language: self.options.language,
            }
        };
        self.plan(
            RenderColorTransformDirection::WorkingToOutput,
            input,
            output,
            request,
        )
    }

    /// Plan an arbitrary OCIO identity-to-identity transform between GPU render nodes.
    ///
    /// Unlike input and output boundary planning, this path preserves residency and
    /// never implies an upload or readback. It is used for explicit effect domains.
    pub fn plan_identity_transform(
        &mut self,
        input: ColorFrameDescriptor,
        transform: &RenderIntermediateColorTransform,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        // Working-to-working matrices can operate directly on associated HDR
        // light. Other intermediate domains still require their existing
        // normalized straight representation.
        let preserve_working_alpha = input.domain == ColorFrameDomain::Working
            && transform.output_domain == ColorFrameDomain::Working
            && transform.output_encoding == ColorFrameEncoding::LinearFloat
            && input.encoding == ColorFrameEncoding::LinearFloat
            && match transform.output_identity {
                OcioColorSpaceIdentity::Working(destination) => {
                    working_conversion_output_alpha(input, destination, &transform.engine)
                        == input.alpha
                }
                _ => false,
            };
        if !preserve_working_alpha {
            require_straight_compatible_color_alpha(input)?;
        }
        let source_identity = frame_space_identity(input.color_space).ok_or_else(|| {
            RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                input,
                input,
                "GPU intermediate cannot use a monitor-device identity",
            )
        })?;
        let output = ColorFrameDescriptor {
            width: input.width,
            height: input.height,
            color_space: identity_frame_space(transform.output_identity),
            domain: transform.output_domain,
            encoding: transform.output_encoding,
            residency: input.residency,
            alpha: input.alpha,
        };
        let request = OcioGpuShaderRequest::ColorSpace {
            engine: transform.engine.clone(),
            src: source_identity,
            dst: transform.output_identity,
            language: self.options.language,
        };
        self.plan(
            RenderColorTransformDirection::Intermediate,
            input,
            output,
            request,
        )
    }

    /// Plan a GPU-resident named transform with a checked source-space boundary.
    pub fn plan_named_transform(
        &mut self,
        input: ColorFrameDescriptor,
        transform: &RenderNamedColorTransform,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        let output = transform.output_descriptor(input)?;
        if input.residency != ColorFrameResidency::Gpu {
            return Err(RenderColorTransformError::execution_failed(
                RenderColorTransformDirection::Intermediate,
                input,
                output,
                "named OCIO GPU plan requires a resident input frame",
            ));
        }
        self.plan(
            RenderColorTransformDirection::Intermediate,
            input,
            output,
            OcioGpuShaderRequest::NamedColorSpace {
                transform: Arc::clone(&transform.processor),
                language: self.options.language,
            },
        )
    }

    fn plan(
        &mut self,
        direction: RenderColorTransformDirection,
        input: ColorFrameDescriptor,
        output: ColorFrameDescriptor,
        request: OcioGpuShaderRequest,
    ) -> Result<RenderColorTransformGpuPlan, RenderColorTransformError> {
        let wgpu = self.cache.prepare_wgpu_execution(request.clone())?;
        let diagnostics = RenderColorTransformDiagnostics {
            backend: RenderColorTransformBackend::OcioGpuShaderPlan,
            direction,
            input,
            output,
            pixel_count: input.pixel_count(),
            used_rgba8_boundary: false,
        };
        Ok(RenderColorTransformGpuPlan {
            direction,
            request,
            wgpu,
            diagnostics,
            requires_source_upload: input.residency == ColorFrameResidency::Cpu,
            requires_output_readback: output.residency == ColorFrameResidency::Cpu,
        })
    }
}

fn frame_space_identity(space: ColorFrameSpace) -> Option<OcioColorSpaceIdentity> {
    match space {
        ColorFrameSpace::Color(space) => Some(OcioColorSpaceIdentity::Color(space)),
        ColorFrameSpace::Working(space) => Some(OcioColorSpaceIdentity::Working(space)),
        ColorFrameSpace::Device(_)
        | ColorFrameSpace::OcioNamed(_)
        | ColorFrameSpace::NonColorData => None,
    }
}

fn identity_frame_space(identity: OcioColorSpaceIdentity) -> ColorFrameSpace {
    match identity {
        OcioColorSpaceIdentity::Color(space) => ColorFrameSpace::Color(space),
        OcioColorSpaceIdentity::Working(space) => ColorFrameSpace::Working(space),
    }
}

pub(crate) fn require_straight_compatible_color_alpha(
    descriptor: ColorFrameDescriptor,
) -> Result<(), RenderColorTransformError> {
    if descriptor.alpha.is_straight_compatible() && descriptor.alpha.is_coverage() {
        Ok(())
    } else {
        Err(RenderColorTransformError::UnsupportedInputAlpha { alpha: descriptor.alpha })
    }
}

/// Structured diagnostics retained for a failed color-transform execution.
///
/// The pair of exact frame descriptors is intentionally preserved rather than
/// projected into strings. It is boxed by [`RenderColorTransformError`] because
/// calibration identities make the pair too large for every successful
/// `Result` value to carry inline.
#[derive(Debug, PartialEq, Eq)]
pub struct RenderColorTransformExecutionFailure {
    /// Logical transform direction.
    pub direction: RenderColorTransformDirection,
    /// Input frame descriptor.
    pub input: ColorFrameDescriptor,
    /// Intended output frame descriptor.
    pub output: ColorFrameDescriptor,
    /// Backend diagnostic reason.
    pub reason: String,
}

/// Error returned by render color transform execution.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RenderColorTransformError {
    /// A complete Float value cannot enter this explicit color/output consumer.
    #[error(transparent)]
    FrameContract(#[from] mondrian_effects::EffectFloatFrameError),
    /// The executor was asked to transform a frame from an unsupported domain.
    #[error("unsupported render color transform input domain: {domain:?}")]
    UnsupportedInputDomain {
        /// Input frame domain.
        domain: ColorFrameDomain,
    },
    /// A frame carried an external color identity where a working identity was required.
    #[error("unsupported render color identity for working transform: {identity:?}")]
    UnsupportedWorkingIdentity {
        /// Actual typed frame identity.
        identity: crate::ColorFrameSpace,
    },
    /// OCIO and public effect/composite stages accept straight coverage only.
    #[error("render color transform requires normalized straight or opaque alpha, got {alpha:?}")]
    UnsupportedInputAlpha {
        /// Rejected RGB/coverage association.
        alpha: crate::ColorFrameAlpha,
    },
    /// The selected color engine failed.
    #[error(
        "render color transform failed ({:?}, {:?} -> {:?}): {}",
        .0.direction,
        .0.input,
        .0.output,
        .0.reason
    )]
    ExecutionFailed(Box<RenderColorTransformExecutionFailure>),
    /// GPU shader planning failed before native execution could be scheduled.
    #[error("render GPU color transform planning failed: {0}")]
    GpuPlanningFailed(#[source] Box<OcioGpuShaderError>),
    /// GPU planning was requested without an OCIO GPU shader cache.
    #[error("render GPU color transform planning requested without a GPU planner")]
    GpuPlannerUnavailable,
    /// A color stage plan cannot be executed by the selected executor.
    #[error("render color stage plan cannot execute on this executor: {reason}")]
    UnsupportedStagePlan {
        /// Diagnostic reason.
        reason: &'static str,
    },
    /// A color stage descriptor did not match the executor input/output.
    #[error("render color stage descriptor mismatch: expected {expected:?}, actual {actual:?}")]
    StageDescriptorMismatch {
        /// Expected descriptor.
        expected: ColorFrameDescriptor,
        /// Actual descriptor.
        actual: ColorFrameDescriptor,
    },
    /// A camera/display transfer space was selected as a linear working space.
    #[error("invalid render working color space: {0}")]
    InvalidWorkingColorSpace(#[from] mondrian_core::InvalidWorkingColorSpace),
}

impl From<OcioGpuShaderError> for RenderColorTransformError {
    fn from(error: OcioGpuShaderError) -> Self {
        Self::GpuPlanningFailed(Box::new(error))
    }
}

impl RenderColorTransformError {
    pub(crate) fn execution_failed(
        direction: RenderColorTransformDirection,
        input: ColorFrameDescriptor,
        output: ColorFrameDescriptor,
        reason: impl Into<String>,
    ) -> Self {
        Self::ExecutionFailed(Box::new(RenderColorTransformExecutionFailure {
            direction,
            input,
            output,
            reason: reason.into(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::types::OcioConfigSource;
    use mondrian_core::{ensure_mondrian_default_ocio_loaded, WorkingRgbaF32Frame};

    fn pinned_custom_engine(source: OcioConfigSource) -> ColorEngine {
        ColorEngine::CustomOcio {
            identity: Box::new(
                mondrian_core::CustomOcioProjectIdentity::from_pinned_parts(
                    source,
                    "0".repeat(64),
                    "0".repeat(64),
                    "Linear Rec.709 (sRGB)".to_owned(),
                    vec![mondrian_core::CustomOcioOutputIdentity::from_pinned_parts(
                        ColorSpace::Rec709,
                        "Test Display".to_owned(),
                        "Test View".to_owned(),
                        "Test Display Color Space".to_owned(),
                        mondrian_core::CustomOcioLookIdentity::None,
                    )
                    .expect("valid Custom OCIO output binding")],
                    Vec::new(),
                    Vec::new(),
                )
                .expect("structurally valid Custom OCIO test identity"),
            ),
        }
    }

    #[test]
    fn cpu_transform_returns_typed_display_boundary_frame() {
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 1,
            height: 1,
            data: vec![[0.5, 0.25, 0.125, 1.0]],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::display(
            ColorSpace::Srgb,
            false,
            ColorEngine::mondrian_standard(),
        );

        let output =
            CpuColorTransformExecutor::transform(&source, &transform).expect("display transform");

        let descriptor = output.frame.descriptor();
        assert_eq!(descriptor.domain, ColorFrameDomain::Display);
        assert_eq!(descriptor.color_space, ColorSpace::Srgb.into());
        assert_eq!(descriptor.encoding, crate::ColorFrameEncoding::EncodedRgba8);
        assert_eq!(output.frame.rgba().len(), 4);
        assert_eq!(
            output.diagnostics.direction,
            RenderColorTransformDirection::WorkingToOutput
        );
        assert_eq!(output.diagnostics.input.domain, ColorFrameDomain::Working);
        assert_eq!(output.diagnostics.output.domain, ColorFrameDomain::Display);
        assert_eq!(output.diagnostics.pixel_count, 1);
        assert!(output.diagnostics.used_rgba8_boundary);
    }

    #[test]
    fn cpu_and_gpu_color_transforms_preserve_opaque_alpha_contract() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let mut source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 1,
            data: vec![[0.5, 0.25, 0.125, 1.0], [0.0, 0.0, 0.0, 1.0]],
            color_space: WorkingColorSpace::LinearRec709,
        });
        source.set_alpha_contract(crate::ColorFrameAlpha::Opaque);
        let transform = RenderColorTransform::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );

        let cpu = CpuColorTransformExecutor::transform(&source, &transform)
            .expect("opaque CPU delivery transform");
        assert_eq!(cpu.frame.descriptor().alpha, crate::ColorFrameAlpha::Opaque);
        assert_eq!(cpu.diagnostics.output.alpha, crate::ColorFrameAlpha::Opaque);

        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );
        let gpu = planner
            .plan_output_transform(source.descriptor(), &transform)
            .expect("opaque GPU delivery transform plan");
        assert_eq!(gpu.diagnostics.output.alpha, crate::ColorFrameAlpha::Opaque);
    }

    #[test]
    fn cpu_transform_executes_explicit_display_view_boundary() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let (display, view) = ColorEngine::mondrian_standard()
            .default_display_view()
            .expect("default display/view");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 1,
            height: 1,
            data: vec![[0.25, 0.5, 0.75, 1.0]],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::display_view(
            ColorSpace::Srgb,
            display,
            view,
            false,
            ColorEngine::mondrian_standard(),
        );

        let output = CpuColorTransformExecutor::transform(&source, &transform)
            .expect("display/view transform");

        assert_eq!(output.frame.descriptor().domain, ColorFrameDomain::Display);
        assert_eq!(
            output.frame.descriptor().color_space,
            ColorSpace::Srgb.into()
        );
        assert_eq!(output.frame.rgba().len(), 4);
    }

    #[test]
    fn input_transform_returns_typed_working_frame() {
        let source =
            CpuEncodedColorFrame::source_rgba8(1, 1, ColorSpace::Rec709, vec![128, 64, 32, 255]);
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );

        let working = CpuColorTransformExecutor::input_to_working(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("input transform");

        let descriptor = working.frame.descriptor();
        assert_eq!(descriptor.domain, ColorFrameDomain::Working);
        assert_eq!(
            descriptor.color_space,
            WorkingColorSpace::LinearRec709.into()
        );
        assert_eq!(descriptor.encoding, crate::ColorFrameEncoding::LinearFloat);
        assert_eq!(working.frame.rgba_f32().data.len(), 1);
        assert_eq!(
            working.diagnostics.direction,
            RenderColorTransformDirection::InputToWorking
        );
        assert_eq!(working.diagnostics.input.domain, ColorFrameDomain::Source);
        assert_eq!(working.diagnostics.output.domain, ColorFrameDomain::Working);
        assert_eq!(working.diagnostics.pixel_count, 1);
        assert!(working.diagnostics.used_rgba8_boundary);
    }

    #[test]
    fn explicit_cpu_color_session_reuses_processor_without_changing_pixels() {
        let source =
            CpuEncodedColorFrame::source_rgba8(1, 1, ColorSpace::Rec709, vec![128, 64, 32, 255]);
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut session = RenderCpuColorExecutionSession::new(4);

        let first = CpuColorTransformExecutor::input_to_working_with_session(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &mut session,
        )
        .expect("first input transform");
        let after_first = session.diagnostics();
        let second = CpuColorTransformExecutor::input_to_working_with_session(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            &mut session,
        )
        .expect("second input transform");
        let after_second = session.diagnostics();

        assert_eq!(first.frame, second.frame);
        assert!(after_first.misses >= 1);
        assert!(after_second.hits > after_first.hits);
        assert_eq!(after_second.entries, 1);
    }

    #[test]
    fn input_transform_failure_carries_boundary_descriptors() {
        let source = CpuEncodedColorFrame::source_rgba8(
            2,
            1,
            ColorSpace::SonySLog3SGamut3Cine,
            vec![128; 2 * 4],
        );
        let missing_path = std::env::temp_dir().join(format!(
            "mondrian-missing-input-ocio-{}.ocio",
            std::process::id()
        ));
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            pinned_custom_engine(OcioConfigSource::Path { path: missing_path }),
        );

        let err = CpuColorTransformExecutor::input_to_working(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect_err("missing explicit OCIO source must fail");

        match err {
            RenderColorTransformError::ExecutionFailed(failure) => {
                assert_eq!(
                    failure.direction,
                    RenderColorTransformDirection::InputToWorking
                );
                assert_eq!(failure.input, source.descriptor());
                assert_eq!(failure.output.domain, ColorFrameDomain::Working);
                assert_eq!(
                    failure.output.color_space,
                    WorkingColorSpace::LinearRec709.into()
                );
                assert_eq!(failure.output.pixel_count(), 2);
                assert!(failure.reason.contains("OCIO config file not found"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn output_transform_failure_carries_boundary_descriptors() {
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 2,
            data: vec![[0.5, 0.25, 0.125, 1.0]; 4],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let missing_path = std::env::temp_dir().join(format!(
            "mondrian-missing-output-ocio-{}.ocio",
            std::process::id()
        ));
        let transform = RenderColorTransform::export(
            ColorSpace::Srgb,
            false,
            pinned_custom_engine(OcioConfigSource::Path { path: missing_path }),
        );

        let err = CpuColorTransformExecutor::transform(&source, &transform)
            .expect_err("missing explicit OCIO source must fail");

        match err {
            RenderColorTransformError::ExecutionFailed(failure) => {
                assert_eq!(
                    failure.direction,
                    RenderColorTransformDirection::WorkingToOutput
                );
                assert_eq!(failure.input, source.descriptor());
                assert_eq!(failure.output.domain, ColorFrameDomain::Export);
                assert_eq!(failure.output.color_space, ColorSpace::Srgb.into());
                assert_eq!(failure.output.encoding, ColorFrameEncoding::EncodedFloat);
                assert_eq!(failure.output.pixel_count(), 4);
                assert!(failure.reason.contains("OCIO config file not found"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn gpu_planner_builds_input_shader_plan_with_explicit_boundaries() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = CpuEncodedColorFrame::source_rgba8(
            2,
            3,
            ColorSpace::SonySLog3SGamut3Cine,
            vec![128; 2 * 3 * 4],
        );
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let plan = planner
            .plan_input_to_working(source.descriptor(), &transform)
            .expect("input GPU plan");

        assert_eq!(
            plan.direction,
            RenderColorTransformDirection::InputToWorking
        );
        assert_eq!(
            plan.diagnostics.backend,
            RenderColorTransformBackend::OcioGpuShaderPlan
        );
        assert_eq!(plan.diagnostics.input.domain, ColorFrameDomain::Source);
        assert_eq!(plan.diagnostics.output.domain, ColorFrameDomain::Working);
        assert_eq!(plan.diagnostics.output.residency, ColorFrameResidency::Gpu);
        assert_eq!(plan.diagnostics.pixel_count, 6);
        assert!(!plan.diagnostics.used_rgba8_boundary);
        assert!(plan.requires_source_upload);
        assert!(!plan.requires_output_readback);
        assert!(!plan.can_execute_in_place_on_gpu());
        assert!(plan.wgpu.blockers.is_empty());
        assert!(plan.wgpu.can_execute());
        assert_eq!(
            plan.request,
            OcioGpuShaderRequest::ColorSpace {
                engine: ColorEngine::mondrian_standard(),
                src: OcioColorSpaceIdentity::Color(ColorSpace::SonySLog3SGamut3Cine),
                dst: OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709),
                language: GpuLanguage::Glsl4_0,
            }
        );
    }

    #[test]
    fn gpu_planner_rejects_premultiplied_input_before_ocio_planning() {
        let mut input =
            CpuEncodedColorFrame::source_rgba8(2, 2, ColorSpace::Rec709, vec![128; 2 * 2 * 4])
                .descriptor();
        input.alpha = crate::ColorFrameAlpha::PremultipliedCoverage;
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let error = planner
            .plan_input_to_working(input, &transform)
            .expect_err("premultiplied RGB must be normalized before OCIO");

        assert_eq!(
            error,
            RenderColorTransformError::UnsupportedInputAlpha {
                alpha: crate::ColorFrameAlpha::PremultipliedCoverage,
            }
        );
    }

    #[test]
    fn gpu_planner_builds_output_shader_plan_from_working_descriptor() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 4,
            height: 5,
            data: vec![[0.5, 0.25, 0.125, 1.0]; 20],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::display(
            ColorSpace::Srgb,
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let plan = planner
            .plan_output_transform(source.descriptor(), &transform)
            .expect("output GPU plan");

        assert_eq!(
            plan.direction,
            RenderColorTransformDirection::WorkingToOutput
        );
        assert_eq!(plan.diagnostics.input.domain, ColorFrameDomain::Working);
        assert_eq!(plan.diagnostics.output.domain, ColorFrameDomain::Display);
        assert_eq!(plan.diagnostics.output.color_space, ColorSpace::Srgb.into());
        assert_eq!(plan.diagnostics.output.residency, ColorFrameResidency::Gpu);
        assert_eq!(plan.diagnostics.pixel_count, 20);
        assert!(plan.requires_source_upload);
        assert!(!plan.requires_output_readback);
        assert_eq!(
            plan.request,
            OcioGpuShaderRequest::ColorSpace {
                engine: ColorEngine::mondrian_standard(),
                src: OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709),
                dst: OcioColorSpaceIdentity::Color(ColorSpace::Srgb),
                language: GpuLanguage::Glsl4_0,
            }
        );
        assert!(plan.wgpu.blockers.is_empty());
        assert!(plan.wgpu.can_execute());
    }

    #[test]
    fn gpu_planner_builds_resident_effect_domain_identity_transform() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let input = ColorFrameDescriptor {
            width: 3840,
            height: 2160,
            color_space: WorkingColorSpace::LinearRec2020.into(),
            domain: ColorFrameDomain::Working,
            encoding: ColorFrameEncoding::LinearFloat,
            residency: ColorFrameResidency::Gpu,
            alpha: crate::ColorFrameAlpha::StraightCoverage,
        };
        let transform = RenderIntermediateColorTransform {
            output_identity: OcioColorSpaceIdentity::Color(ColorSpace::Rec709),
            output_domain: ColorFrameDomain::Effect,
            output_encoding: ColorFrameEncoding::EncodedFloat,
            engine: ColorEngine::mondrian_standard(),
        };
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let plan = planner
            .plan_identity_transform(input, &transform)
            .expect("effect-domain GPU plan");

        assert_eq!(plan.direction, RenderColorTransformDirection::Intermediate);
        assert_eq!(plan.diagnostics.input, input);
        assert_eq!(plan.diagnostics.output.domain, ColorFrameDomain::Effect);
        assert_eq!(
            plan.diagnostics.output.color_space,
            ColorFrameSpace::Color(ColorSpace::Rec709)
        );
        assert_eq!(
            plan.diagnostics.output.encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert_eq!(plan.diagnostics.output.residency, ColorFrameResidency::Gpu);
        assert!(!plan.requires_source_upload);
        assert!(!plan.requires_output_readback);
        assert!(plan.can_execute_in_place_on_gpu());
        assert_eq!(
            plan.request,
            OcioGpuShaderRequest::ColorSpace {
                engine: ColorEngine::mondrian_standard(),
                src: OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec2020),
                dst: OcioColorSpaceIdentity::Color(ColorSpace::Rec709),
                language: GpuLanguage::Glsl4_0,
            }
        );
    }

    #[test]
    fn monitor_adaptation_uses_no_pass_for_identical_program_and_monitor_spaces() {
        let adaptation = RenderMonitorAdaptation::new(
            ColorSpace::Rec709,
            ColorSpace::Rec709,
            ColorEngine::mondrian_standard(),
        )
        .expect("matching display-referred spaces");

        assert!(!adaptation.requires_pass());
        assert_eq!(adaptation.gpu_transform(), None);
    }

    #[test]
    fn monitor_adaptation_plans_sdr_colorimetric_pass_without_transfers() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let adaptation = RenderMonitorAdaptation::new(
            ColorSpace::Rec709,
            ColorSpace::DisplayP3,
            ColorEngine::mondrian_standard(),
        )
        .expect("SDR monitor adaptation");
        let input = ColorFrameDescriptor {
            width: 3840,
            height: 2160,
            color_space: ColorSpace::Rec709.into(),
            domain: ColorFrameDomain::Display,
            encoding: ColorFrameEncoding::EncodedFloat,
            residency: ColorFrameResidency::Gpu,
            alpha: crate::ColorFrameAlpha::StraightCoverage,
        };
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let plan = planner
            .plan_identity_transform(
                input,
                &adaptation.gpu_transform().expect("required adaptation pass"),
            )
            .expect("monitor adaptation GPU plan");

        assert!(adaptation.requires_pass());
        assert_eq!(plan.diagnostics.input, input);
        assert_eq!(plan.diagnostics.output.domain, ColorFrameDomain::Display);
        assert_eq!(
            plan.diagnostics.output.color_space,
            ColorFrameSpace::Color(ColorSpace::DisplayP3)
        );
        assert_eq!(
            plan.diagnostics.output.encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert!(plan.can_execute_in_place_on_gpu());
        assert_eq!(
            plan.request,
            OcioGpuShaderRequest::ColorSpace {
                engine: ColorEngine::mondrian_standard(),
                src: OcioColorSpaceIdentity::Color(ColorSpace::Rec709),
                dst: OcioColorSpaceIdentity::Color(ColorSpace::DisplayP3),
                language: GpuLanguage::Glsl4_0,
            }
        );
    }

    #[test]
    fn monitor_adaptation_rejects_dynamic_range_class_changes() {
        let error = RenderMonitorAdaptation::new(
            ColorSpace::Rec2100Pq,
            ColorSpace::Rec709,
            ColorEngine::mondrian_standard(),
        )
        .expect_err("HDR to SDR requires a rendering transform, not monitor adaptation");

        assert_eq!(
            error,
            RenderMonitorAdaptationError::DynamicRangeClassMismatch {
                program_output: ColorSpace::Rec2100Pq,
                monitor_output: ColorSpace::Rec709,
            }
        );
    }

    #[test]
    fn monitor_adaptation_rejects_non_display_identities() {
        let error = RenderMonitorAdaptation::new(
            ColorSpace::LinearRec2020,
            ColorSpace::Srgb,
            ColorEngine::mondrian_standard(),
        )
        .expect_err("scene-linear program output is invalid");

        assert_eq!(
            error,
            RenderMonitorAdaptationError::UnsupportedProgramOutput {
                color_space: ColorSpace::LinearRec2020,
            }
        );
    }

    #[test]
    fn cpu_monitor_adaptation_converts_encoded_float_without_rgba8_boundary() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let frame = CpuEncodedFloatColorFrame::new(
            EncodedRgbaF32Frame {
                width: 2,
                height: 1,
                data: vec![[0.1, 0.2, 0.3, 1.0], [0.8, 0.6, 0.4, 0.5]],
                color_space: ColorSpace::Rec709,
            },
            ColorFrameDomain::Display,
        );
        let adaptation = RenderMonitorAdaptation::new(
            ColorSpace::Rec709,
            ColorSpace::Srgb,
            ColorEngine::mondrian_standard(),
        )
        .expect("SDR monitor adaptation");

        let result = CpuColorTransformExecutor::monitor_adaptation_float(&frame, &adaptation)
            .expect("CPU monitor adaptation");

        assert_eq!(
            result.diagnostics.direction,
            RenderColorTransformDirection::Intermediate
        );
        assert_eq!(result.diagnostics.input, frame.descriptor());
        assert_eq!(
            result.diagnostics.output.color_space,
            ColorFrameSpace::Color(ColorSpace::Srgb)
        );
        assert_eq!(result.diagnostics.output.domain, ColorFrameDomain::Display);
        assert_eq!(
            result.diagnostics.output.encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert_eq!(result.frame.rgba_f32().data[1][3], 0.5);
    }

    #[test]
    fn effect_domain_planner_builds_gpu_round_trip_without_transfer_nodes() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let input = ColorFrameDescriptor {
            width: 3840,
            height: 2160,
            color_space: WorkingColorSpace::LinearRec2020.into(),
            domain: ColorFrameDomain::Working,
            encoding: ColorFrameEncoding::LinearFloat,
            residency: ColorFrameResidency::Gpu,
            alpha: crate::ColorFrameAlpha::StraightCoverage,
        };
        let domain = mondrian_effects::EffectColorDomain::DisplayEncodedRgb {
            color_space: ColorSpace::Rec709,
        };
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderEffectColorDomainGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let route = planner
            .plan(input, domain, ColorEngine::mondrian_standard())
            .expect("effect color route");
        let to_processing = route.to_processing.expect("working to effect");
        let to_working = route.to_working.expect("effect to working");

        assert_eq!(to_processing.diagnostics.input, input);
        assert_eq!(
            to_processing.diagnostics.output.domain,
            ColorFrameDomain::Effect
        );
        assert_eq!(
            to_processing.diagnostics.output.encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert_eq!(
            to_working.diagnostics.input,
            to_processing.diagnostics.output
        );
        assert_eq!(
            to_working.diagnostics.output.domain,
            ColorFrameDomain::Working
        );
        assert_eq!(
            to_working.diagnostics.output.color_space,
            WorkingColorSpace::LinearRec2020.into()
        );
        assert_eq!(
            to_working.diagnostics.output.encoding,
            ColorFrameEncoding::LinearFloat
        );
        assert!(to_processing.can_execute_in_place_on_gpu());
        assert!(to_working.can_execute_in_place_on_gpu());
    }

    #[test]
    fn gpu_planner_builds_display_view_shader_plan_from_working_descriptor() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let (display, view) = ColorEngine::mondrian_standard()
            .default_display_view()
            .expect("default display/view");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 4,
            height: 5,
            data: vec![[0.5, 0.25, 0.125, 1.0]; 20],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::display_view(
            ColorSpace::Srgb,
            display.clone(),
            view.clone(),
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions::default(),
        );

        let plan = planner
            .plan_output_transform(source.descriptor(), &transform)
            .expect("display/view GPU plan");

        assert_eq!(
            plan.request,
            OcioGpuShaderRequest::DisplayView {
                engine: ColorEngine::mondrian_standard(),
                src: OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709),
                display: display.clone(),
                view: view.clone(),
                language: GpuLanguage::Glsl4_0,
            }
        );
        assert!(plan.wgpu.blockers.is_empty());
        assert!(plan.wgpu.can_execute());
    }

    #[test]
    fn gpu_planner_can_request_cpu_output_readback_boundary() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 2,
            data: vec![[0.5, 0.25, 0.125, 1.0]; 4],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        let mut cache = OcioGpuShaderCache::default();
        let mut planner = RenderColorTransformGpuPlanner::new(
            &mut cache,
            RenderColorTransformGpuOptions {
                output_residency: ColorFrameResidency::Cpu,
                ..RenderColorTransformGpuOptions::default()
            },
        );

        let plan = planner
            .plan_output_transform(source.descriptor(), &transform)
            .expect("output GPU plan");

        assert_eq!(plan.diagnostics.output.residency, ColorFrameResidency::Cpu);
        assert!(plan.requires_output_readback);
        assert!(matches!(
            plan.request,
            OcioGpuShaderRequest::ColorSpace {
                src: OcioColorSpaceIdentity::Working(WorkingColorSpace::LinearRec709),
                dst: OcioColorSpaceIdentity::Color(ColorSpace::Rec709),
                ..
            }
        ));
        assert!(plan.wgpu.blockers.is_empty());
        assert!(plan.wgpu.can_execute());
    }

    #[test]
    fn float_input_transform_bypasses_rgba8_boundary() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = LinearFloatSource::new(
            2,
            2,
            ColorSpace::Aces2065_1,
            vec![
                0.5, 0.25, 0.125, 1.0, 0.8, 0.6, 0.4, 1.0, 0.2, 0.4, 0.6, 1.0, 1.0, 0.5, 0.0, 1.0,
            ],
        );
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec2020,
            false,
            ColorEngine::mondrian_standard(),
        );

        let result = CpuColorTransformExecutor::input_to_working_float(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("float input transform");

        assert_eq!(result.frame.descriptor().domain, ColorFrameDomain::Working);
        assert_eq!(
            result.frame.descriptor().encoding,
            ColorFrameEncoding::LinearFloat
        );
        assert_eq!(result.diagnostics.pixel_count, 4);
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert_eq!(
            result.frame.descriptor().color_space,
            ColorFrameSpace::Working(WorkingColorSpace::LinearRec2020)
        );
        assert_ne!(result.frame.rgba_f32().data[0], [0.5, 0.25, 0.125, 1.0]);
    }

    #[test]
    fn encoded_float_input_transform_preserves_sub_rgba8_values() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let sub_eight_bit = 1.0 / 65_535.0;
        let source = CpuEncodedFloatColorFrame::source_flat_rgba_f32(
            1,
            1,
            ColorSpace::Rec709,
            vec![sub_eight_bit, 0.5, 1.0, 1.0],
        );
        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );

        let result = CpuColorTransformExecutor::input_encoded_float_to_working(
            &source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("encoded float input transform");

        assert_eq!(result.frame.descriptor().domain, ColorFrameDomain::Working);
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert!(result.frame.rgba_f32().data[0][0] > 0.0);
        assert!(result.frame.rgba_f32().data[0][0] < 1.0 / 255.0);
        assert_eq!(result.frame.rgba_f32().data[0][3], 1.0);
    }

    #[test]
    fn float_output_transform_produces_float_frame() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 2,
            data: vec![
                [0.5, 0.25, 0.125, 1.0],
                [0.8, 0.6, 0.4, 1.0],
                [0.2, 0.4, 0.6, 1.0],
                [1.0, 0.5, 0.0, 1.0],
            ],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );

        let result = CpuColorTransformExecutor::transform_float(&source, &transform)
            .expect("float output transform");

        // Float output keeps the encoded output graph domain while avoiding u8 quantization.
        assert_eq!(result.frame.descriptor().domain, ColorFrameDomain::Export);
        assert_eq!(
            result.frame.descriptor().encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert_eq!(result.diagnostics.output.domain, ColorFrameDomain::Export);
        assert_eq!(result.diagnostics.pixel_count, 4);
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert_eq!(
            result.diagnostics.backend,
            RenderColorTransformBackend::CpuOcioFloat
        );
    }

    #[test]
    fn flatten_rgba_f32_pixels_preserves_channel_order() {
        let pixels = [[0.25, 0.5, 0.75, 1.0], [1.25, 1.5, 1.75, 0.5]];

        let flat = flatten_rgba_f32_pixels(&pixels);

        assert_eq!(flat, vec![0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 0.5]);
        assert_eq!(flat.capacity(), pixels.len() * 4);
    }

    #[test]
    fn float_pipeline_avoids_transfer_function_round_trip() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        // Create a float source with linear values.
        let linear_data = vec![0.5, 0.25, 0.125, 1.0];
        let float_source = LinearFloatSource::new(1, 1, ColorSpace::LinearRec709, linear_data);

        let transform = RenderInputTransform::to_working(
            WorkingColorSpace::LinearRec709,
            false,
            ColorEngine::mondrian_standard(),
        );

        let result = CpuColorTransformExecutor::input_to_working_float(
            &float_source,
            &transform,
            mondrian_core::ImageSampling::UNIT_SQUARE,
        )
        .expect("float input");

        // Verify the float path produces a valid working frame without RGBA8 boundary.
        assert_eq!(
            result.frame.descriptor().encoding,
            ColorFrameEncoding::LinearFloat
        );
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert_eq!(result.diagnostics.pixel_count, 1);
        // The output should be in working space with reasonable values.
        let output_data = &result.frame.rgba_f32().data[0];
        assert!(output_data[0] > 0.0 && output_data[0] < 1.0);
        assert!(output_data[3] > 0.9); // Alpha should be preserved
    }

    #[test]
    fn delivery_view_constructor_sets_export_domain_with_display_view() {
        let transform = RenderColorTransform::delivery_view(
            ColorSpace::Srgb,
            "sRGB - Display",
            "ACES 2.0 - SDR 100 nits (Rec.709)",
            true,
            ColorEngine::Aces {
                preset: mondrian_core::types::AcesConfigPreset::StudioV4Aces2Ocio25,
            },
        );

        assert_eq!(transform.output_domain, ColorFrameDomain::Export);
        assert!(transform.display_view.is_some());
        let dv = transform.display_view.as_ref().unwrap();
        assert_eq!(dv.display, "sRGB - Display");
        assert_eq!(dv.view, "ACES 2.0 - SDR 100 nits (Rec.709)");
        assert!(transform.tone_map);
        assert_eq!(transform.output_color_space, ColorSpace::Srgb);
    }

    #[test]
    fn delivery_view_float_path_dispatches_to_display_transform() {
        ensure_mondrian_default_ocio_loaded().expect("default OCIO config");
        let source = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 2,
            data: vec![
                [0.5, 0.25, 0.125, 1.0],
                [0.8, 0.6, 0.4, 1.0],
                [0.2, 0.4, 0.6, 1.0],
                [1.0, 0.5, 0.0, 1.0],
            ],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let transform = RenderColorTransform::delivery_view(
            ColorSpace::Srgb,
            "sRGB - Display",
            "ACES 2.0 - SDR 100 nits (Rec.709)",
            true,
            ColorEngine::Aces {
                preset: mondrian_core::types::AcesConfigPreset::StudioV4Aces2Ocio25,
            },
        );

        let result = CpuColorTransformExecutor::transform_float(&source, &transform)
            .expect("delivery view float transform");

        assert_eq!(result.frame.descriptor().domain, ColorFrameDomain::Export);
        assert_eq!(
            result.frame.descriptor().encoding,
            ColorFrameEncoding::EncodedFloat
        );
        assert!(!result.diagnostics.used_rgba8_boundary);
        assert_eq!(
            result.diagnostics.backend,
            RenderColorTransformBackend::CpuOcioFloat
        );
    }

    mod finite_ocio_boundary_tests {
        use super::*;

        struct MatrixFixture {
            engine: ColorEngine,
            path: std::path::PathBuf,
        }

        impl MatrixFixture {
            fn new() -> Self {
                const CONFIG: &str = r#"ocio_profile_version: 2.1
search_path: .
strictparsing: true
roles:
  default: Linear Rec.2020
  scene_linear: Linear Rec.2020
displays:
  Test Display:
    - !<View> {name: Test View, colorspace: sRGB Encoded Rec.709 (sRGB)}
active_displays: [Test Display]
active_views: [Test View]
colorspaces:
  - !<ColorSpace>
    name: Linear Rec.2020
    isdata: false
  - !<ColorSpace>
    name: Linear Rec.709 (sRGB)
    isdata: false
    to_scene_reference: !<MatrixTransform> {matrix: [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1]}
  - !<ColorSpace>
    name: Camera Rec.709
    isdata: false
    to_scene_reference: !<MatrixTransform> {matrix: [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1]}
  - !<ColorSpace>
    name: sRGB Encoded Rec.709 (sRGB)
    isdata: false
"#;
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("test clock follows the Unix epoch")
                    .as_nanos();
                let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "mondrian-finite-color-matrix-{}-{stamp}-{ordinal}.ocio",
                    std::process::id()
                ));
                std::fs::write(&path, CONFIG)
                    .expect("write a finite, standards-valid matrix config");
                let engine = ColorEngine::custom_ocio(
                    OcioConfigSource::Path { path: path.clone() },
                    WorkingColorSpace::LinearRec2020,
                    ColorSpace::Srgb,
                    "Test Display",
                    "Test View",
                )
                .expect("pin the actual matrix config and display binding");
                Self { engine, path }
            }

            fn input(&self) -> RenderInputTransform {
                RenderInputTransform {
                    working_color_space: WorkingColorSpace::LinearRec2020,
                    tone_map: false,
                    engine: self.engine.clone(),
                    backend: RenderColorTransformBackend::CpuOcioFloat,
                }
            }

            fn monitor(&self, destination: ColorSpace) -> RenderMonitorAdaptation {
                RenderMonitorAdaptation::new(ColorSpace::Rec709, destination, self.engine.clone())
                    .expect("valid same-range display identities")
            }
        }

        impl Drop for MatrixFixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.path);
            }
        }

        fn encoded(
            pixel: [f32; 4],
            color_space: ColorSpace,
            domain: ColorFrameDomain,
        ) -> CpuEncodedFloatColorFrame {
            CpuEncodedFloatColorFrame::new(
                EncodedRgbaF32Frame {
                    width: 1,
                    height: 1,
                    data: vec![pixel],
                    color_space,
                },
                domain,
            )
        }

        fn assert_failed(
            result: Result<RenderInputTransformResult, RenderColorTransformError>,
            context: &str,
        ) {
            assert!(result.is_err(), "{context}");
        }

        #[test]
        fn ocio_finite_boundary_encoded_input_refuses_matrix_overflow_without_evicting_processor() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let mut session = RenderCpuColorExecutionSession::new(1);
            let make = |value| {
                encoded(
                    [value, 0.125, -0.25, 0.5],
                    ColorSpace::Rec709,
                    ColorFrameDomain::Source,
                )
            };
            let positive = CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                &make(0.25),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("prove the requested matrix executes through this public input API");
            assert_eq!(positive.frame.rgba_f32().data, vec![[0.5, 0.25, -0.5, 0.5]]);
            assert_eq!(
                positive.frame.descriptor().alpha,
                crate::ColorFrameAlpha::StraightCoverage
            );
            assert_eq!(positive.diagnostics.output, positive.frame.descriptor());
            let before = session.diagnostics();
            let rejected = CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                &make(f32::MAX),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            );
            let recovered = CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                &make(0.25),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("a consumer sample failure does not invalidate the valid processor");
            assert_eq!(
                recovered.frame.rgba_f32().data,
                positive.frame.rgba_f32().data
            );
            assert_eq!(session.diagnostics().entries, before.entries);
            assert_eq!(session.diagnostics().evictions, before.evictions);
            assert_failed(rejected, "finite encoded input may overflow a valid matrix; do not publish nonfinite working pixels");
        }

        #[test]
        fn ocio_finite_boundary_linear_input_refuses_matrix_overflow_without_evicting_processor() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let mut session = RenderCpuColorExecutionSession::new(1);
            let make = |value| {
                LinearFloatSource::new(
                    1,
                    1,
                    ColorSpace::LinearRec709,
                    vec![value, 0.125, -0.25, 0.5],
                )
            };
            let positive = CpuColorTransformExecutor::input_to_working_float_with_session(
                &make(0.25),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("prove the requested matrix executes through this public linear input API");
            assert_eq!(positive.frame.rgba_f32().data, vec![[0.5, 0.25, -0.5, 0.5]]);
            assert_eq!(
                positive.frame.descriptor().alpha,
                crate::ColorFrameAlpha::StraightCoverage
            );
            assert_eq!(positive.diagnostics.output, positive.frame.descriptor());
            let before = session.diagnostics();
            let rejected = CpuColorTransformExecutor::input_to_working_float_with_session(
                &make(f32::MAX),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            );
            let recovered = CpuColorTransformExecutor::input_to_working_float_with_session(
                &make(0.25),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("a consumer sample failure does not invalidate the valid processor");
            assert_eq!(
                recovered.frame.rgba_f32().data,
                positive.frame.rgba_f32().data
            );
            assert_eq!(session.diagnostics().entries, before.entries);
            assert_eq!(session.diagnostics().evictions, before.evictions);
            assert_failed(rejected, "finite linear input may overflow a valid matrix; do not publish nonfinite working pixels");
        }

        #[test]
        fn ocio_finite_boundary_monitor_refuses_matrix_overflow_without_evicting_processor() {
            let fixture = MatrixFixture::new();
            let adaptation = fixture.monitor(ColorSpace::Srgb);
            let mut session = RenderCpuColorExecutionSession::new(1);
            let make = |value| {
                encoded(
                    [value, 0.125, -0.25, 0.5],
                    ColorSpace::Rec709,
                    ColorFrameDomain::Display,
                )
            };
            let positive = CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                make(0.25),
                &adaptation,
                &mut session,
            )
            .expect("prove the requested matrix executes through this public monitor API");
            assert_eq!(positive.frame.rgba_f32().data, vec![[0.5, 0.25, -0.5, 0.5]]);
            assert_eq!(
                positive.frame.descriptor().alpha,
                crate::ColorFrameAlpha::StraightCoverage
            );
            assert_eq!(positive.diagnostics.output, positive.frame.descriptor());
            let before = session.diagnostics();
            let rejected = CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                make(f32::MAX),
                &adaptation,
                &mut session,
            );
            let recovered = CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                make(0.25),
                &adaptation,
                &mut session,
            )
            .expect("a consumer sample failure does not invalidate the valid processor");
            assert_eq!(
                recovered.frame.rgba_f32().data,
                positive.frame.rgba_f32().data
            );
            assert_eq!(session.diagnostics().entries, before.entries);
            assert_eq!(session.diagnostics().evictions, before.evictions);
            assert!(rejected.is_err(),
                "finite Program Output may overflow a valid monitor matrix; do not publish nonfinite encoded pixels");
        }

        #[test]
        fn ocio_finite_boundary_encoded_input_identity_refuses_nan_without_quantization() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let make = |value| {
                encoded(
                    [value, -0.0, 2.0, 0.5],
                    ColorSpace::LinearRec2020,
                    ColorFrameDomain::Source,
                )
            };
            let positive = CpuColorTransformExecutor::input_encoded_float_to_working(
                &make(f32::MAX),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("identical OCIO names retain a finite extended Float input");
            assert_eq!(
                positive.frame.rgba_f32().data[0].map(f32::to_bits),
                [f32::MAX, -0.0, 2.0, 0.5].map(f32::to_bits)
            );
            assert_failed(
                CpuColorTransformExecutor::input_encoded_float_to_working(
                    &make(f32::NAN),
                    &transform,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                ),
                "an identity encoded import is still a finite Float publication boundary",
            );
        }

        #[test]
        fn ocio_finite_boundary_linear_input_identity_refuses_nan_without_quantization() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let make = |value| {
                LinearFloatSource::new(
                    1,
                    1,
                    WorkingColorSpace::LinearRec2020,
                    vec![value, -0.0, 2.0, 0.5],
                )
            };
            let positive = CpuColorTransformExecutor::input_to_working_float(
                &make(f32::MAX),
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
            )
            .expect("an identity working import retains finite extended samples");
            assert_eq!(
                positive.frame.rgba_f32().data[0].map(f32::to_bits),
                [f32::MAX, -0.0, 2.0, 0.5].map(f32::to_bits)
            );
            assert_failed(
                CpuColorTransformExecutor::input_to_working_float(
                    &make(f32::NAN),
                    &transform,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                ),
                "a zero-pass linear import is still a finite Float publication boundary",
            );
        }

        #[test]
        fn ocio_finite_boundary_monitor_identity_refuses_nan_without_quantization() {
            let fixture = MatrixFixture::new();
            let adaptation = fixture.monitor(ColorSpace::Rec709);
            let make = |value| {
                encoded(
                    [value, -0.0, 2.0, 0.5],
                    ColorSpace::Rec709,
                    ColorFrameDomain::Display,
                )
            };
            let positive =
                CpuColorTransformExecutor::monitor_adaptation_float(&make(f32::MAX), &adaptation)
                    .expect("zero-pass monitor identity retains finite encoded Float samples");
            assert_eq!(
                positive.frame.rgba_f32().data[0].map(f32::to_bits),
                [f32::MAX, -0.0, 2.0, 0.5].map(f32::to_bits)
            );
            assert!(
                CpuColorTransformExecutor::monitor_adaptation_float(&make(f32::NAN), &adaptation)
                    .is_err(),
                "a zero-pass monitor identity still refuses nonfinite publication"
            );
        }

        #[test]
        fn ocio_frame_boundary_encoded_import_refuses_extent_and_actual_alpha_mismatch() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let mut session = RenderCpuColorExecutionSession::new(1);
            let malformed = CpuEncodedFloatColorFrame::new(
                EncodedRgbaF32Frame {
                    width: 2,
                    height: 1,
                    data: vec![[0.25, 0.0, 0.0, 0.5]],
                    color_space: ColorSpace::Rec709,
                },
                ColorFrameDomain::Source,
            );
            assert!(matches!(
                CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                    &malformed,
                    &transform,
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &mut session
                ),
                Err(RenderColorTransformError::FrameContract(
                    mondrian_effects::EffectFloatFrameError::ExtentMismatch {
                        expected: 2,
                        actual: 1
                    }
                ))
            ));
            for (alpha, value) in [
                (crate::ColorFrameAlpha::StraightCoverage, -0.5),
                (crate::ColorFrameAlpha::StraightCoverage, 1.5),
                (crate::ColorFrameAlpha::Opaque, 0.5),
            ] {
                let mut source = encoded(
                    [0.25, 0.0, 0.0, value],
                    ColorSpace::Rec709,
                    ColorFrameDomain::Source,
                );
                source.set_alpha_contract(alpha);
                assert!(matches!(
                    CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                        &source,
                        &transform,
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &mut session
                    ),
                    Err(RenderColorTransformError::FrameContract(
                        mondrian_effects::EffectFloatFrameError::InvalidSample { .. }
                    ))
                ));
            }
            assert_eq!(
                session.diagnostics().misses,
                0,
                "invalid frame contracts are refused before processor construction"
            );
            let mut opaque = encoded(
                [0.25, 0.0, 0.0, 1.0],
                ColorSpace::Rec709,
                ColorFrameDomain::Source,
            );
            opaque.set_alpha_contract(crate::ColorFrameAlpha::Opaque);
            let output = CpuColorTransformExecutor::input_encoded_float_to_working_with_session(
                &opaque,
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("actual Opaque remains Opaque through a valid input transform");
            assert_eq!(
                output.frame.descriptor().alpha,
                crate::ColorFrameAlpha::Opaque
            );
            assert_eq!(
                output.frame.rgba_f32().alpha,
                crate::ColorFrameAlpha::Opaque
            );
            assert_eq!(output.frame.rgba_f32().data, vec![[0.5, 0.0, 0.0, 1.0]]);
        }

        #[test]
        fn ocio_frame_boundary_linear_import_refuses_invalid_coverage_without_rgb_clamping() {
            let fixture = MatrixFixture::new();
            let transform = fixture.input();
            let mut session = RenderCpuColorExecutionSession::new(1);
            for alpha in [-0.5, 1.5] {
                let source = LinearFloatSource::new(
                    1,
                    1,
                    WorkingColorSpace::LinearRec2020,
                    vec![7.0, -3.0, 11.0, alpha],
                );
                assert!(matches!(
                    CpuColorTransformExecutor::input_to_working_float_with_session(
                        &source,
                        &transform,
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &mut session
                    ),
                    Err(RenderColorTransformError::FrameContract(
                        mondrian_effects::EffectFloatFrameError::InvalidSample { .. }
                    ))
                ));
                assert_eq!(
                    source.data(),
                    [7.0, -3.0, 11.0, alpha],
                    "borrowed author source stays unchanged"
                );
            }
            assert_eq!(session.diagnostics().misses, 0);
            let source = LinearFloatSource::new(
                1,
                1,
                WorkingColorSpace::LinearRec2020,
                vec![7.0, -3.0, 11.0, 0.5],
            );
            let output = CpuColorTransformExecutor::input_to_working_float_with_session(
                &source,
                &transform,
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &mut session,
            )
            .expect("negative and HDR RGB are finite valid image signal");
            assert_eq!(output.frame.rgba_f32().data, vec![[7.0, -3.0, 11.0, 0.5]]);
        }

        #[test]
        fn ocio_frame_boundary_monitor_refuses_extent_and_actual_alpha_mismatch() {
            let fixture = MatrixFixture::new();
            let adaptation = fixture.monitor(ColorSpace::Rec709);
            let mut session = RenderCpuColorExecutionSession::new(1);
            let malformed = CpuEncodedFloatColorFrame::new(
                EncodedRgbaF32Frame {
                    width: 2,
                    height: 1,
                    data: vec![[0.25, 0.0, 0.0, 0.5]],
                    color_space: ColorSpace::Rec709,
                },
                ColorFrameDomain::Display,
            );
            assert!(matches!(
                CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                    malformed,
                    &adaptation,
                    &mut session
                ),
                Err(RenderColorTransformError::FrameContract(
                    mondrian_effects::EffectFloatFrameError::ExtentMismatch {
                        expected: 2,
                        actual: 1
                    }
                ))
            ));
            for (alpha, value) in [
                (crate::ColorFrameAlpha::StraightCoverage, -0.5),
                (crate::ColorFrameAlpha::StraightCoverage, 1.5),
                (crate::ColorFrameAlpha::Opaque, 0.5),
            ] {
                let mut source = encoded(
                    [7.0, -3.0, 11.0, value],
                    ColorSpace::Rec709,
                    ColorFrameDomain::Display,
                );
                source.set_alpha_contract(alpha);
                assert!(matches!(
                    CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                        source,
                        &adaptation,
                        &mut session
                    ),
                    Err(RenderColorTransformError::FrameContract(
                        mondrian_effects::EffectFloatFrameError::InvalidSample { .. }
                    ))
                ));
            }
            let mut opaque = encoded(
                [7.0, -3.0, 11.0, 1.0],
                ColorSpace::Rec709,
                ColorFrameDomain::Display,
            );
            opaque.set_alpha_contract(crate::ColorFrameAlpha::Opaque);
            let output = CpuColorTransformExecutor::monitor_adaptation_float_owned_with_session(
                opaque,
                &adaptation,
                &mut session,
            )
            .expect("monitor identity preserves actual Opaque and unbounded finite RGB");
            assert_eq!(
                output.frame.descriptor().alpha,
                crate::ColorFrameAlpha::Opaque
            );
            assert_eq!(output.frame.rgba_f32().data, vec![[7.0, -3.0, 11.0, 1.0]]);
            assert_eq!(
                session.diagnostics().misses,
                0,
                "zero-pass monitor never constructs a processor"
            );
        }

        #[test]
        fn ocio_frame_boundary_working_identity_preserves_extended_association_and_zero_alpha_emission(
        ) {
            let engine = ColorEngine::mondrian_standard();
            engine.ensure_loaded().expect("stock engine available");
            for alpha in [
                crate::ColorFrameAlpha::StraightFloat,
                crate::ColorFrameAlpha::PremultipliedFloat,
            ] {
                for pixel in [
                    [7.0, -3.0, 11.0, 0.0],
                    [7.0, -3.0, 11.0, -0.5],
                    [7.0, -3.0, 11.0, 1.5],
                ] {
                    let source = CpuColorFrame::working(WorkingRgbaF32Frame {
                        sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                        width: 1,
                        height: 1,
                        alpha,
                        data: vec![pixel],
                        color_space: WorkingColorSpace::LinearRec709,
                    });
                    let mut session = RenderCpuColorExecutionSession::new(1);
                    let output = CpuColorTransformExecutor::working_to_working_with_session(&source, WorkingColorSpace::LinearRec709, &engine, &mut session)
                        .expect("finite OCIO input admission must not add a coverage interpretation to a working identity");
                    assert_eq!(output.frame.descriptor().alpha, alpha);
                    assert_eq!(output.frame.rgba_f32().alpha, alpha);
                    assert_eq!(
                        output.frame.rgba_f32().data[0].map(f32::to_bits),
                        pixel.map(f32::to_bits)
                    );
                    assert_eq!(output.diagnostics.input, source.descriptor());
                    assert_eq!(output.diagnostics.output, output.frame.descriptor());
                    assert_eq!(session.diagnostics().misses, 0);
                }
            }
        }
    }

    #[test]
    fn working_module_identity_preserves_actual_association_and_emission() {
        use crate::color::working::WorkingColorModule;
        for pixel in [[0.5, 0.0, 0.0, 0.5], [7.0, -3.0, 11.0, 0.0]] {
            let mut source = CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: 1,
                height: 1,
                data: vec![pixel],
                color_space: WorkingColorSpace::LinearRec709,
            });
            source.set_alpha_contract(crate::ColorFrameAlpha::PremultipliedCoverage);
            let actual = WorkingColorModule::execute_cpu(
                &source,
                WorkingColorSpace::LinearRec709,
                ColorEngine::mondrian_standard(),
                &mut RenderCpuColorExecutionSession::new(0),
            )
            .expect("same working identity retains the complete associated value");
            assert_eq!(
                actual.frame().descriptor().alpha,
                crate::ColorFrameAlpha::PremultipliedCoverage
            );
            assert_eq!(actual.frame().rgba_f32().data, vec![pixel]);
            assert_eq!(actual.transform_diagnostics().input, source.descriptor());
            assert_eq!(
                actual.transform_diagnostics().output,
                actual.frame().descriptor()
            );
        }
    }

    #[test]
    fn working_module_linear_cross_identity_preserves_associated_hdr_and_alpha() {
        use crate::color::working::WorkingColorModule;
        let make = |pixel, alpha| {
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha,
                width: 1,
                height: 1,
                data: vec![pixel],
                color_space: WorkingColorSpace::LinearRec709,
            })
        };
        for pixel in [
            [0.5, -0.25, 0.125, 0.5],
            [7.0, -3.0, 11.0, 0.0],
            [7.0, -3.0, 11.0, -0.5],
            [7.0, -3.0, 11.0, 1.5],
        ] {
            let (straight_alpha, associated_alpha) = if (0.0..=1.0).contains(&pixel[3]) {
                (
                    crate::ColorFrameAlpha::StraightCoverage,
                    crate::ColorFrameAlpha::PremultipliedCoverage,
                )
            } else {
                (
                    crate::ColorFrameAlpha::StraightFloat,
                    crate::ColorFrameAlpha::PremultipliedFloat,
                )
            };
            // The independent RGB input contains the exact same stored RGB,
            // proving a direct linear transform rather than divide/re-associate.
            let straight = make(pixel, straight_alpha);
            let associated = make(pixel, associated_alpha);
            let expected = WorkingColorModule::execute_cpu(
                &straight,
                WorkingColorSpace::LinearRec2020,
                ColorEngine::mondrian_standard(),
                &mut RenderCpuColorExecutionSession::new(0),
            )
            .expect("independent straight Float matrix conversion");
            let actual = WorkingColorModule::execute_cpu(
                &associated,
                WorkingColorSpace::LinearRec2020,
                ColorEngine::mondrian_standard(),
                &mut RenderCpuColorExecutionSession::new(0),
            )
            .expect("proven linear nested working transform retains associated Float");
            assert_eq!(actual.frame().descriptor().alpha, associated_alpha);
            assert_eq!(
                actual.frame().rgba_f32().data,
                expected.frame().rgba_f32().data
            );
            assert_eq!(
                actual.frame().rgba_f32().data[0][3].to_bits(),
                pixel[3].to_bits()
            );
            assert!(actual.frame().rgba_f32().data[0][..3].iter().any(|sample| *sample != 0.0));
        }
    }

    #[test]
    fn public_program_float_output_refuses_nonfinite_ocio_results() {
        use crate::color::program_output::{ProgramOutputBoundary, ProgramOutputModule};
        const CONFIG: &str = r#"ocio_profile_version: 2.1
search_path: .
strictparsing: true
roles:
  default: Linear Rec.2020
  scene_linear: Linear Rec.2020
displays:
  Test Display:
    - !<View> {name: Test View, colorspace: Matrix Output}
active_displays: [Test Display]
active_views: [Test View]
colorspaces:
  - !<ColorSpace>
    name: Linear Rec.2020
    isdata: false
  - !<ColorSpace>
    name: Matrix Output
    isdata: false
    from_scene_reference: !<MatrixTransform> {matrix: [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1]}
"#;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("test clock follows the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mondrian-float-output-matrix-{}-{stamp}.ocio",
            std::process::id()
        ));
        std::fs::write(&path, CONFIG).expect("write a standards-valid finite Matrix OCIO config");
        let engine = ColorEngine::custom_ocio(
            OcioConfigSource::Path { path: path.clone() },
            WorkingColorSpace::LinearRec2020,
            ColorSpace::Rec709,
            "Test Display",
            "Test View",
        )
        .expect("pin the actual matrix config and authored display binding");
        let boundary = ProgramOutputBoundary::export_view(
            ColorSpace::Rec709,
            "Test Display",
            "Test View",
            false,
            engine,
        );
        let make = |value| {
            CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: 1,
                height: 1,
                data: vec![[value, 0.0, 0.0, 1.0]],
                color_space: WorkingColorSpace::LinearRec2020,
            })
        };
        let finite = ProgramOutputModule::execute_cpu_float(
            &make(0.25),
            &boundary,
            &mut RenderCpuColorExecutionSession::new(0),
        )
        .expect("independently prove the authored matrix executes");
        assert_eq!(finite.frame.rgba_f32().data, vec![[0.5, 0.0, 0.0, 1.0]]);
        let rejected = ProgramOutputModule::execute_cpu_float(
            &make(f32::MAX),
            &boundary,
            &mut RenderCpuColorExecutionSession::new(0),
        );
        std::fs::remove_file(path).expect("remove the owned test OCIO config");
        assert!(rejected.is_err(), "finite Float inputs may overflow a valid OCIO matrix; encoded publication must refuse them");
    }

    #[test]
    fn cpu_output_materializes_finite_native_coverage_in_the_existing_output_clone() {
        ensure_mondrian_default_ocio_loaded().expect("stock OCIO");
        let transform = RenderColorTransform::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        for (alpha, sample, expected) in [
            (
                crate::ColorFrameAlpha::StraightFloat,
                [0.5_f32, 1.0, 1.5, 0.5],
                [0.5, 1.0, 1.5, 0.5],
            ),
            (
                crate::ColorFrameAlpha::PremultipliedFloat,
                [0.25, 0.5, 0.75, 0.5],
                [0.5, 1.0, 1.5, 0.5],
            ),
        ] {
            let source = CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                width: 1,
                height: 1,
                alpha,
                data: vec![sample],
                color_space: WorkingColorSpace::LinearRec709,
            });
            let output = CpuColorTransformExecutor::transform_float(&source, &transform)
                .expect("ordinary native coverage remains a usable output route");
            assert_eq!(
                source.rgba_f32().data,
                [sample],
                "borrowed program value must remain complete and unchanged"
            );
            assert_eq!(output.diagnostics.input.alpha, alpha);
            assert_eq!(
                output.frame.descriptor().alpha,
                crate::ColorFrameAlpha::StraightCoverage
            );
            let oracle = CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                width: 1,
                height: 1,
                alpha: crate::ColorFrameAlpha::StraightCoverage,
                data: vec![expected],
                color_space: WorkingColorSpace::LinearRec709,
            });
            let expected_output = CpuColorTransformExecutor::transform_float(&oracle, &transform)
                .expect("independent straight numerical oracle");
            assert_eq!(
                output.frame.rgba_f32().data,
                expected_output.frame.rgba_f32().data
            );
        }
    }

    #[test]
    fn cpu_output_refuses_unclosed_emission_extended_alpha_and_division_overflow() {
        let transform = RenderColorTransform::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        for sample in [
            [7.0_f32, -3.0, 11.0, 0.0],
            [1.0, 2.0, 3.0, -0.5],
            [1.0, 2.0, 3.0, 1.5],
            [f32::MAX, 0.0, 0.0, f32::MIN_POSITIVE],
        ] {
            let source = CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                width: 1,
                height: 1,
                alpha: crate::ColorFrameAlpha::PremultipliedFloat,
                data: vec![sample],
                color_space: WorkingColorSpace::LinearRec709,
            });
            assert!(matches!(
                CpuColorTransformExecutor::transform_float(&source, &transform),
                Err(RenderColorTransformError::FrameContract(_))
            ));
            assert_eq!(source.rgba_f32().data, [sample]);
        }
    }

    #[test]
    fn public_program_output_admits_representable_native_float_coverage_at_one_owned_boundary() {
        use crate::color::program_output::{ProgramOutputBoundary, ProgramOutputModule};
        let boundary = ProgramOutputBoundary::export(
            ColorSpace::Rec709,
            false,
            ColorEngine::mondrian_standard(),
        );
        let straight = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            width: 1,
            height: 1,
            alpha: crate::ColorFrameAlpha::StraightCoverage,
            data: vec![[1.0, -0.5, 0.25, 0.5]],
            color_space: WorkingColorSpace::LinearRec709,
        });
        let expected = ProgramOutputModule::execute_cpu_float(
            &straight,
            &boundary,
            &mut RenderCpuColorExecutionSession::new(0),
        )
        .expect("independent ordinary straight output");
        for (alpha, pixel) in [
            (
                crate::ColorFrameAlpha::StraightFloat,
                [1.0, -0.5, 0.25, 0.5],
            ),
            (
                crate::ColorFrameAlpha::PremultipliedFloat,
                [0.5, -0.25, 0.125, 0.5],
            ),
            (
                crate::ColorFrameAlpha::PremultipliedCoverage,
                [0.5, -0.25, 0.125, 0.5],
            ),
        ] {
            let actual_source = CpuColorFrame::working(WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                width: 1,
                height: 1,
                alpha,
                data: vec![pixel],
                color_space: WorkingColorSpace::LinearRec709,
            });
            let result = ProgramOutputModule::execute_cpu_float(
                &actual_source,
                &boundary,
                &mut RenderCpuColorExecutionSession::new(0),
            )
            .expect("actual format is admitted at the CPU output materializer");
            assert_eq!(result.frame.rgba_f32().data, expected.frame.rgba_f32().data);
            assert_eq!(
                result.output_descriptor.alpha,
                crate::ColorFrameAlpha::StraightCoverage
            );
            assert_eq!(result.color_diagnostics.input, actual_source.descriptor());
            assert_eq!(
                actual_source.rgba_f32().data,
                vec![pixel],
                "the borrowed working frame is never rewritten"
            );
        }
        let emission = CpuColorFrame::working(WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            width: 1,
            height: 1,
            alpha: crate::ColorFrameAlpha::PremultipliedFloat,
            data: vec![[7.0, -3.0, 11.0, 0.0]],
            color_space: WorkingColorSpace::LinearRec709,
        });
        assert!(
            matches!(
                ProgramOutputModule::execute_cpu_float(
                    &emission,
                    &boundary,
                    &mut RenderCpuColorExecutionSession::new(0)
                ),
                Err(RenderColorTransformError::FrameContract(_))
            ),
            "unrepresentable emission produces a typed consumer refusal before OCIO publication"
        );
    }
}
