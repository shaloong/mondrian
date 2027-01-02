//! CPU working-space composition and final raster output adaptation.
//!
//! This Module is the sole CPU execution path from a resolved Viewer plan to
//! either a working-linear frame or an encoded UI raster. Timeline traversal,
//! decode scheduling, GPU planning, and final presentation arbitration remain
//! outside it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mondrian_core::types::{BlendMode, ColorSpace};
use mondrian_core::{OcioColorSpaceIdentity, OutputTransformIntentResolutionError};
use mondrian_effects::{
    mask_path_stroke::MaskPathStrokeError, AutoCorrectError, CompiledEffectGraph,
    EffectExecutionError, EffectFloatExecutionError, EffectFloatUnsupportedReason,
    ShadowHighlightError,
};
use mondrian_renderer::{
    color::{
        MonitorColorModule, ProgramOutputBoundary, ProgramOutputBoundaryError, ProgramOutputModule,
        ProgramOutputRole, RenderColorStageDiagnostics,
    },
    CpuColorFrame, RenderColorTransformDiagnostics, RenderColorTransformError,
    RenderMonitorAdaptationError, TimelineAdjustmentLayer, TimelineCompositeDiagnostics,
    TimelineCompositeElement, TimelineCompositeError, TimelineCompositeOptions,
    TimelineCompositeScratch, TimelineCrossDissolveLayer, TimelineEffectColorRuntime,
    TimelineMediaLayer, TimelineSolidColorLayer, TimelineTransitionInput,
};
use mondrian_timeline::sequence::ProgramColorContext;

use super::preview_media_frame::MediaPreviewWorkingFrameError;
use super::preview_unavailability::{PreviewOutputStage, PreviewUnavailability};
use super::preview_viewer_plan::{ResolvedPreviewElement, ResolvedPreviewTransitionInput};

/// Typed failure from the shared CPU Preview execution path.
#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum PreviewCpuExecutionError {
    #[error("auxiliary source registration is blocked: {detail}")]
    AuxiliaryRegistration { detail: String },
    #[error(transparent)]
    WorkingFrame(#[from] MediaPreviewWorkingFrameError),
    #[error("Timeline composition failed: {0}")]
    TimelineComposite(#[from] TimelineCompositeError),
    #[error("Preview Program Output {identity:?} is not an encoded color identity")]
    ProgramOutputIdentity { identity: OcioColorSpaceIdentity },
    #[error("Preview Program Output transform is blocked: {0}")]
    ProgramOutputTransform(#[from] OutputTransformIntentResolutionError),
    #[error("Preview monitor adaptation is blocked: {0}")]
    MonitorAdaptation(#[from] RenderMonitorAdaptationError),
    #[error("Preview final color execution failed: {source}")]
    FinalColorTransform {
        #[source]
        source: std::sync::Arc<RenderColorTransformError>,
    },
    #[error("Preview signal monitoring failed: {source}")]
    SignalMonitoring {
        #[source]
        source: std::sync::Arc<mondrian_renderer::color::CpuSignalMonitoringError>,
    },
}

impl From<mondrian_effects::EffectFloatFrameError> for PreviewCpuExecutionError {
    fn from(error: mondrian_effects::EffectFloatFrameError) -> Self {
        Self::TimelineComposite(TimelineCompositeError::FloatEffect {
            reason: EffectFloatExecutionError::FrameContract(error),
        })
    }
}

impl PreviewCpuExecutionError {
    pub(crate) fn exclusive_instance_wait(&self) -> Option<mondrian_core::EffectProcessorOwnerId> {
        match self {
            Self::TimelineComposite(TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::CustomProcessor(error),
            })
            | Self::TimelineComposite(TimelineCompositeError::EncodedEffect(error)) => {
                error.exclusive_instance_wait()
            }
            _ => None,
        }
    }

    /// Borrow the actual canonical bank disposition without parsing text.
    pub(crate) fn processor_blocked(
        &self,
    ) -> Option<&Arc<mondrian_effects::EffectProcessorFeedbackReceipt>> {
        match self {
            Self::TimelineComposite(TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::CustomProcessor(error),
            }) => error.processor_blocked(),
            Self::TimelineComposite(TimelineCompositeError::EncodedEffect(error)) => {
                error.processor_blocked()
            }
            _ => None,
        }
    }

    /// Project this execution error into the shared terminal Preview contract.
    pub(crate) fn unavailability(&self) -> PreviewUnavailability {
        if let Some(origin) = self.exclusive_instance_wait() {
            return PreviewUnavailability::blocked(
                PreviewOutputStage::TimelineComposite,
                self.to_string(),
            )
            .with_exclusive_instance_wait(Some(origin));
        }
        match self {
            Self::AuxiliaryRegistration { .. } => PreviewUnavailability::blocked(
                PreviewOutputStage::InputAdaptation,
                self.to_string(),
            ),
            Self::WorkingFrame(MediaPreviewWorkingFrameError::NativeSurfaceRequiresGpu {
                ..
            })
            | Self::WorkingFrame(MediaPreviewWorkingFrameError::CpuYuvRequiresGpu) => {
                PreviewUnavailability::blocked(
                    PreviewOutputStage::InputAdaptation,
                    self.to_string(),
                )
            }
            Self::WorkingFrame(MediaPreviewWorkingFrameError::InputColorTransform { .. }) => {
                PreviewUnavailability::failed(PreviewOutputStage::InputAdaptation, self.to_string())
            }
            Self::TimelineComposite(error) => {
                let stage = PreviewOutputStage::TimelineComposite;
                let (detail, stopped) = match error {
                    TimelineCompositeError::FloatEffect {
                        reason: EffectFloatExecutionError::MaskPathStroke(reason),
                    } => (reason.to_string(), *reason == MaskPathStrokeError::Canceled),
                    TimelineCompositeError::FloatEffect {
                        reason: EffectFloatExecutionError::ParticleSystem(reason),
                    } => (reason.to_string(), false),
                    TimelineCompositeError::FloatEffect {
                        reason: EffectFloatExecutionError::Stopped { .. },
                    } => (self.to_string(), true),
                    _ => (self.to_string(), false),
                };
                if stopped {
                    PreviewUnavailability::stopped(stage, detail)
                } else if timeline_composite_is_blocked(error) {
                    PreviewUnavailability::blocked(stage, detail)
                } else {
                    PreviewUnavailability::failed(stage, detail)
                }
            }
            Self::ProgramOutputIdentity { .. } | Self::ProgramOutputTransform(_) => {
                PreviewUnavailability::blocked(PreviewOutputStage::ProgramOutput, self.to_string())
            }
            Self::MonitorAdaptation(_) => PreviewUnavailability::blocked(
                PreviewOutputStage::MonitorAdaptation,
                self.to_string(),
            ),
            Self::FinalColorTransform { .. } | Self::SignalMonitoring { .. } => {
                PreviewUnavailability::failed(PreviewOutputStage::ProgramOutput, self.to_string())
            }
        }
    }
}

fn timeline_composite_is_blocked(error: &TimelineCompositeError) -> bool {
    match error {
        TimelineCompositeError::EffectDomainBlocked { .. } => true,
        TimelineCompositeError::LegacyRgba8WorkingCompositeForbidden { .. } => true,
        TimelineCompositeError::EncodedEffect(EffectExecutionError::FloatInput { error }) => {
            float_execution_is_blocked(error)
        }
        TimelineCompositeError::EncodedEffect(error) => matches!(
            error,
            EffectExecutionError::ColorDomainConversionRequired { .. }
                | EffectExecutionError::ColorDomainBlocked { .. }
                | EffectExecutionError::InvalidColorDomainPlan
                | EffectExecutionError::CustomProcessorUnavailable { .. }
                | EffectExecutionError::ProcessorUserBlocked { .. }
                | EffectExecutionError::ImageScaleNotAdmitted { .. }
                | EffectExecutionError::InputUnavailable { .. }
                | EffectExecutionError::AuxiliaryFrameMissing { .. }
                | EffectExecutionError::InvalidAuxiliaryFrame { .. }
                | EffectExecutionError::AuxiliaryWorkingSetBudgetExceeded { .. }
                | EffectExecutionError::AuxiliaryRequiresFloat32
        ),
        TimelineCompositeError::FloatEffect { reason } => float_execution_is_blocked(reason),
        TimelineCompositeError::MediaFrameContractMismatch { .. }
        | TimelineCompositeError::MediaFrameStorageLengthMismatch { .. } => false,
        TimelineCompositeError::CpuWorkingSet(_) => true,
    }
}

fn float_execution_is_blocked(mut error: &EffectFloatExecutionError) -> bool {
    // Follow the original input cause without allocating or growing the stack
    // with nested graph depth. The waiting provider is not the failed input.
    loop {
        match error {
            EffectFloatExecutionError::CustomProcessor(EffectExecutionError::FloatInput {
                error: input,
            }) => error = input,
            EffectFloatExecutionError::UnsupportedNode { reason, .. } => {
                return !matches!(
                    reason,
                    EffectFloatUnsupportedReason::ColorDomainTransitionFailed { .. }
                );
            }
            EffectFloatExecutionError::ExecutionContract(_)
            | EffectFloatExecutionError::MaskRasterFailed { .. }
            | EffectFloatExecutionError::FrameContract(
                mondrian_effects::EffectFloatFrameError::ConsumerNotAdmitted { .. },
            ) => return true,
            EffectFloatExecutionError::CustomProcessor(error) => {
                return matches!(
                    error,
                    EffectExecutionError::CustomProcessorUnavailable { .. }
                        | EffectExecutionError::ProcessorUserBlocked { .. }
                        | EffectExecutionError::ImageScaleNotAdmitted { .. }
                        | EffectExecutionError::InputUnavailable { .. }
                )
            }
            EffectFloatExecutionError::AuxiliaryInput(error) => {
                return matches!(
                    error,
                    EffectExecutionError::ColorDomainConversionRequired { .. }
                        | EffectExecutionError::ColorDomainBlocked { .. }
                        | EffectExecutionError::InvalidColorDomainPlan
                        | EffectExecutionError::CustomProcessorUnavailable { .. }
                        | EffectExecutionError::ProcessorUserBlocked { .. }
                        | EffectExecutionError::ImageScaleNotAdmitted { .. }
                        | EffectExecutionError::InputUnavailable { .. }
                        | EffectExecutionError::AuxiliaryFrameMissing { .. }
                        | EffectExecutionError::InvalidAuxiliaryFrame { .. }
                        | EffectExecutionError::AuxiliaryWorkingSetBudgetExceeded { .. }
                        | EffectExecutionError::AuxiliaryRequiresFloat32
                )
            }
            EffectFloatExecutionError::GlassFailed { .. } => return true,
            EffectFloatExecutionError::MaskPathStroke(reason) => {
                return matches!(
                    reason,
                    MaskPathStrokeError::InvalidGeometry { .. }
                        | MaskPathStrokeError::InvalidControl { .. }
                        | MaskPathStrokeError::BudgetExceeded { .. }
                        | MaskPathStrokeError::DabPhaseLimitExceeded
                        | MaskPathStrokeError::RegionOutsideExtent
                )
            }
            EffectFloatExecutionError::MotionWarp(reason) => {
                use mondrian_effects::MotionWarpError;
                return matches!(
                    reason,
                    MotionWarpError::Coordinates
                        | MotionWarpError::Grid
                        | MotionWarpError::Degenerate
                );
            }
            EffectFloatExecutionError::PointTrails(reason) => {
                use mondrian_effects::PointTrailsError;
                return matches!(
                    reason,
                    PointTrailsError::Budget
                        | PointTrailsError::Geometry
                        | PointTrailsError::Smoothing
                );
            }
            EffectFloatExecutionError::ParticleSystem(reason) => {
                return matches!(
                    reason,
                    mondrian_effects::particle_system::ParticleError::InvalidControl(_)
                        | mondrian_effects::particle_system::ParticleError::Time(_)
                        | mondrian_effects::particle_system::ParticleError::IndexBudget
                )
            }
            EffectFloatExecutionError::AutoCorrect(AutoCorrectError::TemporalWindowRequired)
            | EffectFloatExecutionError::ShadowHighlight(
                ShadowHighlightError::TemporalWindowRequired,
            ) => return true,
            EffectFloatExecutionError::OcioColorSpaceTransform(_)
            | EffectFloatExecutionError::AutoCorrect(_)
            | EffectFloatExecutionError::ShadowHighlight(_)
            | EffectFloatExecutionError::PaintBucket(_)
            | EffectFloatExecutionError::PixelBurst(_)
            | EffectFloatExecutionError::SphereGrid(_)
            | EffectFloatExecutionError::Plasma(_)
            | EffectFloatExecutionError::ContourLights(_)
            | EffectFloatExecutionError::Paint(_)
            | EffectFloatExecutionError::Liquify(_)
            | EffectFloatExecutionError::DeadPixelFixer(_)
            | EffectFloatExecutionError::Caustics(_)
            | EffectFloatExecutionError::WaveWorld(_)
            | EffectFloatExecutionError::Fog3D(_)
            | EffectFloatExecutionError::TimeDisplacement(_)
            | EffectFloatExecutionError::CardField(_)
            | EffectFloatExecutionError::Shatter(_)
            | EffectFloatExecutionError::Foam(_)
            | EffectFloatExecutionError::VideoCollage(_) => return false,
            EffectFloatExecutionError::FrameContract(_)
            | EffectFloatExecutionError::ImageSupport(_)
            | EffectFloatExecutionError::Stopped { .. }
            | EffectFloatExecutionError::MissingOutput { .. }
            | EffectFloatExecutionError::WorkingSetBudgetExceeded { .. } => return false,
        }
    }
}

/// CPU Preview execution timings independent of any diagnostics projection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PreviewCpuExecutionDurations {
    pub(crate) working_prepare_us: u64,
    pub(crate) cpu_composite_us: u64,
    pub(crate) cpu_output_boundary_us: u64,
}

pub(crate) struct PreviewCompositeOutput {
    pub(crate) rgba: Vec<u8>,
    /// Exact post-effect/post-composite working frame before display adaptation.
    pub(crate) working_frame: CpuColorFrame,
    pub(crate) composite_diagnostics: TimelineCompositeDiagnostics,
    pub(crate) input_color_diagnostics: Vec<RenderColorTransformDiagnostics>,
    pub(crate) input_color_stage_diagnostics: RenderColorStageDiagnostics,
    pub(crate) color_diagnostics: RenderColorTransformDiagnostics,
    pub(crate) monitor_color_diagnostics: Option<RenderColorTransformDiagnostics>,
    pub(crate) color_stage_diagnostics: RenderColorStageDiagnostics,
    pub(crate) execution_durations: PreviewCpuExecutionDurations,
}

pub(crate) struct PreviewWorkingCompositeOutput {
    pub(crate) frame: CpuColorFrame,
    pub(crate) composite_diagnostics: TimelineCompositeDiagnostics,
    pub(crate) input_color_diagnostics: Vec<RenderColorTransformDiagnostics>,
    pub(crate) input_color_stage_diagnostics: RenderColorStageDiagnostics,
    pub(crate) execution_durations: PreviewCpuExecutionDurations,
}

enum PreviewWorkingElement<'a> {
    SolidColor(TimelineSolidColorLayer),
    Adjustment(TimelineAdjustmentLayer),
    RegisteredTransition(&'a mondrian_renderer::TimelineRegisteredTransitionPlan),
    Media {
        frame_index: usize,
        opacity: f32,
        blend_mode: BlendMode,
        transform: [f32; 6],
        effect_graph: Arc<CompiledEffectGraph>,
        frame_seed: i64,
        processor_input_plan: Option<Arc<mondrian_renderer::PreparedTimelineClipInputPlan>>,
    },
    CrossDissolve {
        left: PreviewWorkingTransitionInput,
        right: PreviewWorkingTransitionInput,
        progress: f32,
    },
}

enum PreviewWorkingTransitionInput {
    Transparent,
    SolidColor(TimelineSolidColorLayer),
    Media {
        frame_index: usize,
        opacity: f32,
        blend_mode: BlendMode,
        transform: [f32; 6],
        effect_graph: Arc<CompiledEffectGraph>,
        frame_seed: i64,
        processor_input_plan: Option<Arc<mondrian_renderer::PreparedTimelineClipInputPlan>>,
    },
}

fn preview_processor_checkpoint(
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<(), PreviewCpuExecutionError> {
    control.checkpoint().map_err(|reason| {
        TimelineCompositeError::FloatEffect {
            reason: EffectFloatExecutionError::Stopped { reason },
        }
        .into()
    })
}

pub(crate) fn composite_resolved_preview_working(
    width: u32,
    height: u32,
    resolved: &[ResolvedPreviewElement],
    color_context: &ProgramColorContext,
    sampling: mondrian_core::ImageSampling,
    scratch: &mut TimelineCompositeScratch,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<PreviewWorkingCompositeOutput, PreviewCpuExecutionError> {
    composite_resolved_preview_working_with_inputs(
        width,
        height,
        resolved,
        color_context,
        sampling,
        scratch,
        control,
        None,
        None,
    )
}

pub(crate) fn composite_resolved_preview_working_with_inputs(
    width: u32,
    height: u32,
    resolved: &[ResolvedPreviewElement],
    color_context: &ProgramColorContext,
    sampling: mondrian_core::ImageSampling,
    scratch: &mut TimelineCompositeScratch,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut mondrian_renderer::TimelineProcessorInputExecution<'_>>,
    observe: Option<&mut mondrian_renderer::timeline_composite::TimelineCompositeLayerObserver<'_>>,
) -> Result<PreviewWorkingCompositeOutput, PreviewCpuExecutionError> {
    preview_processor_checkpoint(control)?;
    let working_prepare_started_at = Instant::now();
    let mut working_frames = Vec::new();
    let mut working_elements = Vec::with_capacity(resolved.len());
    let mut input_color_diagnostics = Vec::new();
    let mut input_color_stage_diagnostics = RenderColorStageDiagnostics::default();

    let mut auxiliary_bindings = Vec::new();
    let mut auxiliary_occurrences = Vec::new();
    for (index, mut element) in resolved.iter().enumerate() {
        while let ResolvedPreviewElement::WithAuxiliary { element: inner, inputs } = element {
            for input in inputs {
                auxiliary_bindings.push(input);
                if !input.sources.is_empty() {
                    auxiliary_occurrences.push((index, input.side));
                }
            }
            element = inner;
        }
    }
    super::preview_auxiliary::preflight_auxiliary_composite(
        width,
        height,
        resolved,
        &auxiliary_bindings,
        scratch,
    )?;
    let auxiliary_rasters = super::preview_auxiliary::prepare_auxiliary_rasters(
        &auxiliary_bindings,
        scratch,
        control,
        &mut input_color_diagnostics,
        &mut input_color_stage_diagnostics,
    )?;
    let auxiliary_inputs = auxiliary_rasters.iter().map(|set| set.inputs()).collect::<Vec<_>>();
    let auxiliary_sets = auxiliary_rasters
        .iter()
        .zip(&auxiliary_inputs)
        .zip(auxiliary_occurrences)
        .map(|((set, inputs), (index, side))| {
            mondrian_renderer::TimelineAuxiliaryInputs::new(
                &set.binding.graph,
                set.binding.primary_extent,
                inputs,
            )
            .for_occurrence(index, side)
        })
        .collect::<Vec<_>>();

    for element in resolved {
        preview_processor_checkpoint(control)?;
        let element = element.without_auxiliary();
        match element {
            ResolvedPreviewElement::WithAuxiliary { .. } => unreachable!("context was peeled"),
            ResolvedPreviewElement::SolidColor(layer) => {
                working_elements.push(PreviewWorkingElement::SolidColor(layer.clone()));
            }
            ResolvedPreviewElement::HeterogeneousSolidColor { layer, .. } => {
                working_elements.push(PreviewWorkingElement::SolidColor(layer.clone()));
            }
            ResolvedPreviewElement::Adjustment(layer) => {
                working_elements.push(PreviewWorkingElement::Adjustment(layer.clone()));
            }
            ResolvedPreviewElement::RegisteredTransition { plan, .. } => {
                working_elements.push(PreviewWorkingElement::RegisteredTransition(plan));
            }
            ResolvedPreviewElement::Media {
                frame,
                opacity,
                blend_mode,
                transform,
                effect_graph,
                frame_seed,
                prepared_effect_route,
                ..
            } => {
                let working = frame.working_frame_with_session(scratch.color_execution_mut())?;
                if let Some(diagnostics) = working.color_diagnostics {
                    input_color_diagnostics.push(diagnostics);
                }
                input_color_stage_diagnostics.accumulate(working.stage_diagnostics);
                let frame_index = working_frames.len();
                working_frames.push(working.frame);
                working_elements.push(PreviewWorkingElement::Media {
                    frame_index,
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    transform: *transform,
                    effect_graph: Arc::clone(effect_graph),
                    frame_seed: *frame_seed,
                    processor_input_plan: prepared_effect_route
                        .as_ref()
                        .and_then(|route| route.processor_input_plan())
                        .cloned(),
                });
            }
            ResolvedPreviewElement::CrossDissolve { left, right, progress } => {
                let left = prepare_transition_input(
                    left,
                    &mut working_frames,
                    &mut input_color_diagnostics,
                    &mut input_color_stage_diagnostics,
                    scratch.color_execution_mut(),
                )?;
                let right = prepare_transition_input(
                    right,
                    &mut working_frames,
                    &mut input_color_diagnostics,
                    &mut input_color_stage_diagnostics,
                    scratch.color_execution_mut(),
                )?;
                working_elements.push(PreviewWorkingElement::CrossDissolve {
                    left,
                    right,
                    progress: *progress,
                });
            }
        }
    }

    let elements: Vec<_> = working_elements
        .iter()
        .map(|element| match element {
            PreviewWorkingElement::SolidColor(layer) => {
                TimelineCompositeElement::SolidColor(layer.clone())
            }
            PreviewWorkingElement::Adjustment(layer) => {
                TimelineCompositeElement::Adjustment(layer.clone())
            }
            PreviewWorkingElement::RegisteredTransition(plan) => {
                TimelineCompositeElement::RegisteredTransition(
                    plan.composite_layer(plan.output_alpha()),
                )
            }
            PreviewWorkingElement::Media {
                frame_index,
                opacity,
                blend_mode,
                transform,
                effect_graph,
                frame_seed,
                processor_input_plan,
            } => TimelineCompositeElement::Media(TimelineMediaLayer {
                frame: &working_frames[*frame_index],
                opacity: *opacity,
                blend_mode: *blend_mode,
                transform: *transform,
                effect_graph: Arc::clone(effect_graph),
                frame_seed: *frame_seed,

                processor_input_plan: processor_input_plan.clone(),
            }),
            PreviewWorkingElement::CrossDissolve { left, right, progress } => {
                TimelineCompositeElement::CrossDissolve(TimelineCrossDissolveLayer {
                    left: lower_transition_input(left, &working_frames),
                    right: lower_transition_input(right, &working_frames),
                    progress: *progress,
                })
            }
        })
        .collect();
    let working_prepare_us = duration_us(working_prepare_started_at.elapsed());
    let cpu_composite_started_at = Instant::now();
    let composite =
        mondrian_renderer::timeline_composite::composite_timeline_elements_color_frame_observed(
            width,
            height,
            &elements,
            TimelineCompositeOptions::default(),
            TimelineEffectColorRuntime::new(
                color_context.engine(),
                color_context.working_color_space(),
                sampling,
            )
            .with_auxiliary_inputs(&auxiliary_sets),
            scratch,
            control,
            inputs,
            observe,
        )?;
    let cpu_composite_us = duration_us(cpu_composite_started_at.elapsed());
    Ok(PreviewWorkingCompositeOutput {
        frame: composite.frame,
        composite_diagnostics: composite.diagnostics,
        input_color_diagnostics,
        input_color_stage_diagnostics,
        execution_durations: PreviewCpuExecutionDurations {
            working_prepare_us,
            cpu_composite_us,
            ..PreviewCpuExecutionDurations::default()
        },
    })
}

fn prepare_transition_input(
    input: &ResolvedPreviewTransitionInput,
    working_frames: &mut Vec<CpuColorFrame>,
    input_color_diagnostics: &mut Vec<RenderColorTransformDiagnostics>,
    input_color_stage_diagnostics: &mut RenderColorStageDiagnostics,
    color_session: &mut mondrian_renderer::RenderCpuColorExecutionSession,
) -> Result<PreviewWorkingTransitionInput, PreviewCpuExecutionError> {
    Ok(match input {
        ResolvedPreviewTransitionInput::Transparent => PreviewWorkingTransitionInput::Transparent,
        ResolvedPreviewTransitionInput::SolidColor(solid) => {
            PreviewWorkingTransitionInput::SolidColor(solid.clone())
        }
        ResolvedPreviewTransitionInput::HeterogeneousSolidColor { layer, .. } => {
            PreviewWorkingTransitionInput::SolidColor(layer.clone())
        }
        ResolvedPreviewTransitionInput::Media {
            frame,
            opacity,
            blend_mode,
            transform,
            effect_graph,
            frame_seed,
            prepared_effect_route,
            ..
        } => {
            let working = frame.working_frame_with_session(color_session)?;
            if let Some(diagnostics) = working.color_diagnostics {
                input_color_diagnostics.push(diagnostics);
            }
            input_color_stage_diagnostics.accumulate(working.stage_diagnostics);
            let frame_index = working_frames.len();
            working_frames.push(working.frame);
            PreviewWorkingTransitionInput::Media {
                frame_index,
                opacity: *opacity,
                blend_mode: *blend_mode,
                transform: *transform,
                effect_graph: Arc::clone(effect_graph),
                frame_seed: *frame_seed,
                processor_input_plan: prepared_effect_route
                    .as_ref()
                    .and_then(|route| route.processor_input_plan())
                    .cloned(),
            }
        }
    })
}

fn lower_transition_input<'a>(
    input: &'a PreviewWorkingTransitionInput,
    frames: &'a [CpuColorFrame],
) -> TimelineTransitionInput<'a> {
    match input {
        PreviewWorkingTransitionInput::Transparent => TimelineTransitionInput::Transparent,
        PreviewWorkingTransitionInput::SolidColor(solid) => {
            TimelineTransitionInput::SolidColor(solid.clone())
        }
        PreviewWorkingTransitionInput::Media {
            frame_index,
            opacity,
            blend_mode,
            transform,
            effect_graph,
            frame_seed,
            processor_input_plan,
        } => TimelineTransitionInput::Media(TimelineMediaLayer {
            frame: &frames[*frame_index],
            opacity: *opacity,
            blend_mode: *blend_mode,
            transform: *transform,
            effect_graph: Arc::clone(effect_graph),
            frame_seed: *frame_seed,

            processor_input_plan: processor_input_plan.clone(),
        }),
    }
}

pub(crate) fn output_boundary_from_color_context(
    color_context: &ProgramColorContext,
) -> Result<ProgramOutputBoundary, PreviewCpuExecutionError> {
    ProgramOutputModule::boundary(ProgramOutputRole::Display, color_context).map_err(|error| {
        match error {
            ProgramOutputBoundaryError::WorkingOnly { .. } => {
                PreviewCpuExecutionError::ProgramOutputIdentity {
                    identity: color_context.output_color_space(),
                }
            }
            ProgramOutputBoundaryError::Intent(error) => {
                PreviewCpuExecutionError::ProgramOutputTransform(error)
            }
        }
    })
}

#[cfg(any(test, feature = "validation"))]
pub(crate) fn composite_resolved_preview(
    width: u32,
    height: u32,
    resolved: &[ResolvedPreviewElement],
    color_context: &ProgramColorContext,
    sampling: mondrian_core::ImageSampling,
    scratch: &mut TimelineCompositeScratch,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<PreviewCompositeOutput, PreviewCpuExecutionError> {
    let composite = composite_resolved_preview_working(
        width,
        height,
        resolved,
        color_context,
        sampling,
        scratch,
        control,
    )?;
    let result = present_preview_working(composite, color_context, scratch);
    preview_processor_checkpoint(control)?;
    result
}

pub(crate) fn composite_resolved_preview_with_signal_monitoring(
    width: u32,
    height: u32,
    resolved: &[ResolvedPreviewElement],
    color_context: &ProgramColorContext,
    sampling: mondrian_core::ImageSampling,
    tap: mondrian_core::ProgramScopesTap,
    settings: mondrian_core::SignalMonitoringSettings,
    scratch: &mut TimelineCompositeScratch,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
) -> Result<PreviewCompositeOutput, PreviewCpuExecutionError> {
    let composite = composite_resolved_preview_working(
        width,
        height,
        resolved,
        color_context,
        sampling,
        scratch,
        control,
    )?;
    let result = present_preview_working_with_signal_monitoring(
        composite,
        color_context,
        tap,
        settings,
        scratch,
    );
    preview_processor_checkpoint(control)?;
    result
}

/// Apply only the production Program Output/monitor boundary to an already
/// materialized working composite, including a verified Timeline cache hit.
pub(crate) fn present_preview_working(
    composite: PreviewWorkingCompositeOutput,
    color_context: &ProgramColorContext,
    scratch: &mut TimelineCompositeScratch,
) -> Result<PreviewCompositeOutput, PreviewCpuExecutionError> {
    let output_boundary_started_at = Instant::now();
    let mut execution_durations = composite.execution_durations;
    let boundary = output_boundary_from_color_context(color_context)?;
    let adaptation = MonitorColorModule::plan(&boundary, ColorSpace::Srgb)?;
    MonitorColorModule::present_cpu_rgba8(
        &composite.frame,
        &boundary,
        &adaptation,
        scratch.color_execution_mut(),
    )
    .map(|output| {
        execution_durations.cpu_output_boundary_us =
            duration_us(output_boundary_started_at.elapsed());
        PreviewCompositeOutput {
            rgba: output.rgba,
            working_frame: composite.frame,
            composite_diagnostics: composite.composite_diagnostics,
            input_color_diagnostics: composite.input_color_diagnostics,
            input_color_stage_diagnostics: composite.input_color_stage_diagnostics,
            color_diagnostics: output.program_color_diagnostics,
            monitor_color_diagnostics: output.monitor_color_diagnostics,
            color_stage_diagnostics: output.stage_diagnostics,
            execution_durations,
        }
    })
    .map_err(|source| PreviewCpuExecutionError::FinalColorTransform {
        source: std::sync::Arc::new(source),
    })
}

pub(crate) fn present_preview_working_with_signal_monitoring(
    composite: PreviewWorkingCompositeOutput,
    color_context: &ProgramColorContext,
    tap: mondrian_core::ProgramScopesTap,
    settings: mondrian_core::SignalMonitoringSettings,
    scratch: &mut TimelineCompositeScratch,
) -> Result<PreviewCompositeOutput, PreviewCpuExecutionError> {
    if !settings.is_active() {
        return present_preview_working(composite, color_context, scratch);
    }
    let output_boundary_started_at = Instant::now();
    let mut execution_durations = composite.execution_durations;
    let boundary = output_boundary_from_color_context(color_context)?;
    let adaptation = MonitorColorModule::plan(&boundary, ColorSpace::Srgb)?;
    MonitorColorModule::present_cpu_rgba8_with_signal_monitoring(
        &composite.frame,
        &boundary,
        &adaptation,
        tap,
        settings,
        scratch.color_execution_mut(),
    )
    .map(|output| {
        execution_durations.cpu_output_boundary_us =
            duration_us(output_boundary_started_at.elapsed());
        PreviewCompositeOutput {
            rgba: output.rgba,
            working_frame: composite.frame,
            composite_diagnostics: composite.composite_diagnostics,
            input_color_diagnostics: composite.input_color_diagnostics,
            input_color_stage_diagnostics: composite.input_color_stage_diagnostics,
            color_diagnostics: output.program_color_diagnostics,
            monitor_color_diagnostics: output.monitor_color_diagnostics,
            color_stage_diagnostics: output.stage_diagnostics,
            execution_durations,
        }
    })
    .map_err(|source| PreviewCpuExecutionError::SignalMonitoring {
        source: std::sync::Arc::new(source),
    })
}

fn duration_us(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::preview_unavailability::PreviewUnavailabilityDisposition;
    use mondrian_effects::{
        ContourLightsError, PaintBucketError, PixelBurstError, SphereGridError,
    };

    #[test]
    fn auxiliary_input_refusals_are_blocked_without_processor_feedback() {
        for error in [
            EffectExecutionError::AuxiliaryFrameMissing { slot: 2 },
            EffectExecutionError::InvalidAuxiliaryFrame { slot: 2, reason: "format_mismatch" },
            EffectExecutionError::AuxiliaryWorkingSetBudgetExceeded {
                required_bytes: 80,
                budget_bytes: 79,
            },
        ] {
            for error in [
                TimelineCompositeError::EncodedEffect(error.clone()),
                TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::AuxiliaryInput(error.clone()),
                },
            ] {
                let error = PreviewCpuExecutionError::TimelineComposite(error);
                assert!(error.processor_blocked().is_none());
                let unavailable = error.unavailability();
                assert_eq!(
                    unavailable.disposition(),
                    PreviewUnavailabilityDisposition::Blocked
                );
                assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
                assert_eq!(unavailable.code(), "preview.blocked.timeline_composite");
            }
        }
        assert!(timeline_composite_is_blocked(
            &TimelineCompositeError::EncodedEffect(EffectExecutionError::AuxiliaryRequiresFloat32,)
        ));
    }

    #[test]
    fn auto_correct_temporal_window_is_blocked_but_invalid_authored_fields_fail() {
        use AutoCorrectError::{NonFinite, OutOfRange, TemporalWindowRequired};
        use PreviewUnavailabilityDisposition::{Blocked, Failed};

        for (reason, disposition, detail) in [
            (TemporalWindowRequired, Blocked, "TemporalWindowRequired"),
            (NonFinite("trim_black"), Failed, "NonFinite(\"trim_black\")"),
            (
                OutOfRange("trim_black"),
                Failed,
                "OutOfRange(\"trim_black\")",
            ),
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::AutoCorrect(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), disposition);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(detail));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn shadow_highlight_temporal_window_is_blocked_but_invalid_authored_fields_fail() {
        use PreviewUnavailabilityDisposition::{Blocked, Failed};
        use ShadowHighlightError::{NonFinite, OutOfRange, TemporalWindowRequired, WrongType};

        for (reason, disposition, detail) in [
            (TemporalWindowRequired, Blocked, "TemporalWindowRequired"),
            (
                NonFinite { parameter: "temporal_smoothing" },
                Failed,
                "NonFinite",
            ),
            (
                OutOfRange { parameter: "scene_detection" },
                Failed,
                "OutOfRange",
            ),
            (WrongType { parameter: "auto_amounts" }, Failed, "WrongType"),
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::ShadowHighlight(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), disposition);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(detail));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn paint_bucket_errors_are_final_failures_not_capability_blockers() {
        use PreviewUnavailabilityDisposition::Failed;

        for reason in [
            PaintBucketError::NonFinite("tolerance"),
            PaintBucketError::OutOfRange("opacity"),
            PaintBucketError::InvalidOption { field: "stroke", code: 0 },
            PaintBucketError::InvalidPixelBuffer,
            PaintBucketError::ExtentOverflow,
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::PaintBucket(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), Failed);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(&format!("{reason:?}")));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn pixel_burst_errors_are_final_failures_not_capability_blockers() {
        use PreviewUnavailabilityDisposition::Failed;

        for reason in [
            PixelBurstError::NonFinite("force"),
            PixelBurstError::OutOfRange("grid_spacing"),
            PixelBurstError::InvalidOption { field: "object", code: 9 },
            PixelBurstError::InvalidFrameRate,
            PixelBurstError::InvalidPixelBuffer,
            PixelBurstError::ExtentOverflow,
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::PixelBurst(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), Failed);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(&format!("{reason:?}")));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn sphere_grid_errors_are_final_failures_not_capability_blockers() {
        use PreviewUnavailabilityDisposition::Failed;

        for reason in [
            SphereGridError::NonFinite("scatter"),
            SphereGridError::OutOfRange("ball_size"),
            SphereGridError::InvalidOption { field: "coloring", code: 9 },
            SphereGridError::InvalidPixelBuffer,
            SphereGridError::ExtentOverflow,
            SphereGridError::AllocationFailed,
            SphereGridError::NonFiniteInput,
            SphereGridError::NonFiniteOutput,
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::SphereGrid(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), Failed);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(&format!("{reason:?}")));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn point_trails_preserve_budget_blockers_and_broken_frame_failures() {
        use mondrian_effects::PointTrailsError;
        use PreviewUnavailabilityDisposition::{Blocked, Failed};
        for (reason, disposition) in [
            (PointTrailsError::Budget, Blocked),
            (PointTrailsError::Geometry, Blocked),
            (PointTrailsError::Smoothing, Blocked),
            (PointTrailsError::FrameLength, Failed),
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::PointTrails(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), disposition);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn contour_lights_errors_are_final_failures_not_capability_blockers() {
        use PreviewUnavailabilityDisposition::Failed;

        for reason in [
            ContourLightsError::NonFinite("width"),
            ContourLightsError::OutOfRange("segments"),
            ContourLightsError::InvalidPixelBuffer,
            ContourLightsError::ExtentOverflow,
            ContourLightsError::AllocationFailed { resource: "preblur" },
            ContourLightsError::NonFiniteInput,
            ContourLightsError::MissingAuxiliary,
            ContourLightsError::InvalidMaskGeometry(MaskPathStrokeError::InvalidGeometry {
                reason: "test",
            }),
            ContourLightsError::BudgetExceeded { resource: "mask vertices", limit: 1 },
            ContourLightsError::InvalidBoundary,
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::ContourLights(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), Failed);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(&format!("{reason:?}")));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn unit_scale_admission_is_a_blocked_capability_in_both_error_paths() {
        let actual_sampling = mondrian_core::ImageSampling::from_uniform_f32(
            mondrian_core::SampleAspectRatio::SQUARE,
            0.5,
        )
        .unwrap();
        for error in [
            TimelineCompositeError::EncodedEffect(EffectExecutionError::ImageScaleNotAdmitted {
                requirement: mondrian_effects::EffectImageScaleRequirement::Unit,
                actual_sampling,
            }),
            TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::ImageScaleNotAdmitted {
                        requirement: mondrian_effects::EffectImageScaleRequirement::Unit,
                        actual_sampling,
                    },
                ),
            },
        ] {
            let unavailable = PreviewCpuExecutionError::TimelineComposite(error).unavailability();
            assert_eq!(
                unavailable.disposition(),
                PreviewUnavailabilityDisposition::Blocked
            );
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert_eq!(unavailable.code(), "preview.blocked.timeline_composite");
        }
    }

    #[test]
    fn upstream_float_cause_preserves_disposition_in_both_error_paths() {
        let frame_bytes = std::mem::size_of::<[f32; 4]>();
        for (cause, disposition) in [
            (
                EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: frame_bytes,
                    budget_bytes: frame_bytes - 1,
                },
                PreviewUnavailabilityDisposition::Failed,
            ),
            (
                EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::CustomProcessorUnavailable {
                        key: "missing.upstream.definition".to_owned(),
                    },
                ),
                PreviewUnavailabilityDisposition::Blocked,
            ),
            (
                EffectFloatExecutionError::MissingOutput {
                    node_id: mondrian_effects::EffectGraphNodeId(7),
                },
                PreviewUnavailabilityDisposition::Failed,
            ),
        ] {
            for depth in [0, 2] {
                let reason = (0..depth).fold(cause.clone(), |error, _| {
                    EffectFloatExecutionError::CustomProcessor(EffectExecutionError::FloatInput {
                        error: Box::new(error),
                    })
                });
                for error in [
                    TimelineCompositeError::FloatEffect { reason: reason.clone() },
                    TimelineCompositeError::EncodedEffect(EffectExecutionError::FloatInput {
                        error: Box::new(reason),
                    }),
                ] {
                    let unavailable =
                        PreviewCpuExecutionError::TimelineComposite(error).unavailability();
                    assert_eq!(unavailable.disposition(), disposition);
                    assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
                    if disposition == PreviewUnavailabilityDisposition::Blocked {
                        assert!(unavailable.detail().contains("missing.upstream.definition"));
                    }
                }
            }
        }
    }

    #[test]
    fn unsupported_source_output_is_a_blocked_timeline_capability() {
        let error =
            PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::UnsupportedNode {
                    node_id: mondrian_effects::EffectGraphNodeId(9),
                    reason: EffectFloatUnsupportedReason::UnsupportedGraphNode {
                        kind: "source_output_format_not_admitted",
                    },
                },
            });
        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Blocked
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert_eq!(unavailable.code(), "preview.blocked.timeline_composite");
        assert!(unavailable.detail().contains("source_output_format_not_admitted"));
    }

    #[test]
    fn effect_domain_blocker_keeps_blocked_disposition_and_stage() {
        let error = PreviewCpuExecutionError::TimelineComposite(
            TimelineCompositeError::EffectDomainBlocked {
                media_effect: 1,
                solid_effect: 0,
                adjustment_effect: 0,
            },
        );

        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Blocked
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert_eq!(unavailable.code(), "preview.blocked.timeline_composite");
        assert!(unavailable.detail().contains("effect color domain is blocked"));
    }

    #[test]
    fn forbidden_working_precision_is_a_blocked_preview_capability() {
        let error = PreviewCpuExecutionError::TimelineComposite(
            TimelineCompositeError::LegacyRgba8WorkingCompositeForbidden { effect_graphs: 1 },
        );

        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Blocked
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert_eq!(unavailable.code(), "preview.blocked.timeline_composite");
        assert!(unavailable.detail().contains("Float32 working composite"));
    }

    #[test]
    fn custom_processor_failure_keeps_failed_disposition_and_stage() {
        let error = PreviewCpuExecutionError::TimelineComposite(
            TimelineCompositeError::EncodedEffect(EffectExecutionError::CustomProcessorFailed {
                key: "vendor.effect".to_owned(),
                reason: "processor panic isolated".to_owned(),
            }),
        );

        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Failed
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert_eq!(unavailable.code(), "preview.failed.timeline_composite");
        assert!(unavailable.detail().contains("processor panic isolated"));
    }

    #[test]
    fn float_custom_processor_failure_keeps_failed_disposition() {
        let error =
            PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::CustomProcessor(
                    EffectExecutionError::CustomProcessorFailed {
                        key: "vendor.float_effect".to_owned(),
                        reason: "worker exited".to_owned(),
                    },
                ),
            });

        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Failed
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert!(unavailable.detail().contains("worker exited"));
    }

    #[test]
    fn mask_path_stroke_projects_admission_failure_and_cancellation() {
        use PreviewUnavailabilityDisposition::{Blocked, Failed, Stopped};

        for (reason, disposition, detail) in [
            (
                MaskPathStrokeError::InvalidGeometry { reason: "invalid curve" },
                Blocked,
                "invalid curve",
            ),
            (
                MaskPathStrokeError::BudgetExceeded { resource: "dabs", limit: 12 },
                Blocked,
                "dabs budget exceeded (limit 12)",
            ),
            (
                MaskPathStrokeError::InvalidPixelBuffer,
                Failed,
                "RGBA buffer",
            ),
            (MaskPathStrokeError::Canceled, Stopped, "was canceled"),
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::MaskPathStroke(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), disposition);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(detail));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn particle_preview_errors_keep_their_typed_detail() {
        use mondrian_effects::particle_system::ParticleError;
        use PreviewUnavailabilityDisposition::{Blocked, Failed};

        for (reason, disposition, detail) in [
            (
                ParticleError::InvalidControl("rate"),
                Blocked,
                "invalid particle emitter control rate",
            ),
            (
                ParticleError::Allocation,
                Failed,
                "could not allocate particle raster storage",
            ),
        ] {
            let error =
                PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                    reason: EffectFloatExecutionError::ParticleSystem(reason),
                });
            let unavailable = error.unavailability();
            assert_eq!(unavailable.disposition(), disposition);
            assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
            assert!(unavailable.detail().contains(detail));
            assert!(error.processor_blocked().is_none());
        }
    }

    #[test]
    fn invalid_mask_raster_keeps_blocked_disposition_and_typed_detail() {
        let error =
            PreviewCpuExecutionError::TimelineComposite(TimelineCompositeError::FloatEffect {
                reason: EffectFloatExecutionError::MaskRasterFailed {
                    node_id: mondrian_effects::EffectGraphNodeId(9),
                    source: mondrian_effects::MaskRasterError::InvalidGeometry {
                        reason: "Path control points must be finite",
                    },
                },
            });

        let unavailable = error.unavailability();
        assert_eq!(
            unavailable.disposition(),
            PreviewUnavailabilityDisposition::Blocked
        );
        assert_eq!(unavailable.stage(), PreviewOutputStage::TimelineComposite);
        assert!(unavailable.detail().contains("Path control points must be finite"));
    }
}
