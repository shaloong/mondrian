//! The two ownership modes of the single ordered Float compositor.

use super::*;
use mondrian_effects::{
    EffectFloatFrame, EffectFloatFrameView, EffectFrameExtent, EffectProcessorInputRegion,
    EffectProcessorResources,
};

pub(super) enum FloatGraphExecution<'a, 'bank, 'aux> {
    Resident {
        effects: &'a mut EffectExecutionSession,
        color: &'a mut crate::RenderCpuColorExecutionSession,
        runtime: TimelineEffectColorRuntime<'a>,
        max_active_bytes: usize,
    },
    Borrowed {
        resources: &'a mut EffectProcessorResources<'bank>,
        held_bytes: usize,
        auxiliary: TimelineAuxiliaryInvocation<'aux>,
        canvas_sampling: mondrian_core::ImageSampling,
    },
}

pub(super) fn float_bytes(
    parts: impl IntoIterator<Item = usize>,
) -> Result<usize, EffectFloatExecutionError> {
    parts.into_iter().try_fold(0usize, |total, bytes| {
        total.checked_add(bytes).ok_or_else(float_size_overflow)
    })
}

pub(super) fn float_pixel_bytes(pixels: usize) -> Result<usize, EffectFloatExecutionError> {
    pixels
        .checked_mul(std::mem::size_of::<[f32; 4]>())
        .ok_or_else(float_size_overflow)
}

/// Exact identity placement requires only the target pixels. Other transforms
/// can read outside this rectangle, including the taps of the resampler.
pub(super) fn identity_composite_coverage(
    graph: &CompiledEffectGraph,
    extent: EffectFrameExtent,
    transform: [f32; 6],
    blend_mode: BlendMode,
) -> EffectProcessorInputRegion {
    if transform == [1., 0., 0., 0., 1., 0.]
        && blend_mode == BlendMode::Normal
        && !graph.execution_envelope().requires_continuity_session()
        && let (Ok(width), Ok(height)) = (
            i32::try_from(extent.width()),
            i32::try_from(extent.height()),
        )
    {
        EffectProcessorInputRegion::PixelBounds { min: [0, 0], max: [width, height] }
    } else {
        EffectProcessorInputRegion::FullFrame
    }
}

fn float_size_overflow() -> EffectFloatExecutionError {
    EffectFloatExecutionError::FrameContract(
        mondrian_effects::EffectFloatFrameError::ExtentOverflow,
    )
}

impl FloatCompositeBuffers {
    pub(super) fn retained_bytes(&self) -> Result<usize, EffectFloatExecutionError> {
        float_bytes([
            float_pixel_bytes(self.solid_fill_f32.capacity())?,
            float_pixel_bytes(self.transition_left_f32.capacity())?,
            float_pixel_bytes(self.transition_right_f32.capacity())?,
        ])
    }
}

impl FloatGraphExecution<'_, '_, '_> {
    /// Select the auxiliary-input occurrence for the next graph invocation.
    /// Resident execution carries the author-visible runtime; a borrowed
    /// execution admits host rasters through its explicit owner instead.
    pub(super) fn at_occurrence(&mut self, index: usize, side: TimelineAuxiliarySide) {
        match self {
            Self::Resident { runtime, .. } => *runtime = runtime.at_occurrence(index, side),
            Self::Borrowed { auxiliary, .. } => *auxiliary = auxiliary.at_occurrence(index, side),
        }
    }

    pub(super) fn named(
        &mut self,
        output: EffectFloatFrame,
        layer: &TimelineRegisteredTransitionLayer<'_>,
        other_live_bytes: usize,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
        let binding = layer.evaluator.binding_at(layer.sequence_time);
        match self {
            Self::Resident { effects, .. } => effects.execute_named_processor_f32_owned(
                output,
                &binding,
                layer.evaluator.definition_key(),
                layer.params,
                layer.frame_seed,
                other_live_bytes,
                control,
            ),
            Self::Borrowed { resources, held_bytes, .. } => {
                let live = float_bytes([*held_bytes, other_live_bytes, output.retained_bytes()])?;
                resources.execute_named_processor_f32_owned(
                    output,
                    &binding,
                    layer.evaluator.definition_key(),
                    layer.params,
                    layer.frame_seed,
                    live,
                    control,
                )
            }
        }
    }
    /// `live_bytes` is the complete additional backing, not an increment.
    /// Source/work backing already admitted by the parent belongs to held_bytes.
    pub(super) fn admit(&mut self, live_bytes: usize) -> Result<(), EffectFloatExecutionError> {
        if let Self::Borrowed { resources, held_bytes, .. } = self {
            let required = float_bytes([*held_bytes, live_bytes])?;
            resources.acquire_transient(required).map_err(|error| {
                EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: error.required_bytes,
                    budget_bytes: error.available_bytes,
                }
            })?;
        }
        Ok(())
    }

    pub(super) fn graph(
        &mut self,
        input: EffectFloatFrameView<'_>,
        graph: &Arc<CompiledEffectGraph>,
        frame_seed: i64,
        transform: [f32; 6],
        live_bytes: usize,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
        match self {
            Self::Resident { effects, color, runtime, .. } => apply_effect_graph_f32(
                effects, color, input, graph, frame_seed, transform, *runtime, control,
            ),
            Self::Borrowed { resources, held_bytes, auxiliary, canvas_sampling } => {
                let auxiliary = auxiliary.auxiliary_for(graph, input.extent())?;
                let projected = project_effect_graph(graph, transform, *canvas_sampling);
                let graph = projected.as_ref().unwrap_or(graph);
                resources.execute_compiled_input_f32_with_auxiliary(
                    input,
                    graph,
                    frame_seed,
                    float_bytes([*held_bytes, live_bytes])?,
                    auxiliary,
                    control,
                )
            }
        }
    }

    /// Preserve independent provider images until the original placement step.
    /// Fixed-frame graphs retain their existing cache and pixel execution.
    pub(super) fn image_graph(
        &mut self,
        input: EffectFloatFrameView<'_>,
        graph: &Arc<CompiledEffectGraph>,
        frame_seed: i64,
        transform: [f32; 6],
        coverage: EffectProcessorInputRegion,
        active_bytes: usize,
        scratch_bytes: usize,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<FloatLayerInput<'static>, EffectFloatExecutionError> {
        let live_bytes = float_bytes([active_bytes, scratch_bytes])?;
        let output = if !graph.has_image_output_processors() {
            FloatLayerInput::Frame(
                self.graph(input, graph, frame_seed, transform, live_bytes, control)?,
            )
        } else {
            let sampling = match self {
                Self::Resident { runtime, .. } => runtime.sampling,
                Self::Borrowed { canvas_sampling, .. } => *canvas_sampling,
            };
            let projected = project_effect_graph(graph, transform, sampling);
            let image = match self {
                Self::Resident { effects, color, runtime, .. } => {
                    let auxiliary = runtime.auxiliary_for(graph, input.extent())?;
                    let mut convert = |pixels: &mut [[f32; 4]], transition| {
                        runtime.process_transition(pixels, transition, color)
                    };
                    control.with_borrowed_domain_processor(&mut convert, |control| {
                        effects.execute_compiled_image_coverage_from_frame_f32_with_auxiliary(
                            input,
                            projected.as_ref().unwrap_or(graph),
                            frame_seed,
                            coverage,
                            auxiliary,
                            control,
                        )
                    })?
                }
                Self::Borrowed { resources, held_bytes, auxiliary, .. } => {
                    let auxiliary = auxiliary.auxiliary_for(graph, input.extent())?;
                    let graph = projected.as_ref().unwrap_or(graph);
                    resources.execute_compiled_input_image_coverage_from_frame_f32_with_auxiliary(
                        input,
                        graph,
                        frame_seed,
                        coverage,
                        float_bytes([*held_bytes, live_bytes])?,
                        auxiliary,
                        control,
                    )?
                }
            };
            FloatLayerInput::Image(image)
        };
        // Core bounded the processing allocation under its own grant. Actual
        // returned capacity must now enter the compositor's original grant
        // before publication or further allocation; a late refusal never replays.
        if let Self::Resident { max_active_bytes, .. } = self {
            // Reusable scratch already has its separate owner grant. It is
            // counted in borrowed Core working memory, not counted again as a
            // transient compositor frame. Actual output capacity is transient.
            let required = float_bytes([active_bytes, output.retained_bytes()])?;
            if required > *max_active_bytes {
                return Err(EffectFloatExecutionError::WorkingSetBudgetExceeded {
                    required_bytes: required,
                    budget_bytes: *max_active_bytes,
                });
            }
        } else {
            self.admit(float_bytes([live_bytes, output.retained_bytes()])?)?;
        }
        Ok(output)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn pass(
        &mut self,
        base: EffectFloatFrame,
        graph: &Arc<CompiledEffectGraph>,
        opacity: f32,
        policy: mondrian_core::EffectPassBlendPolicy,
        frame_seed: i64,
        live_bytes: usize,
        control: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
        match self {
            Self::Resident { effects, color, runtime, .. } => apply_effect_graph_pass_f32(
                effects, color, base, graph, opacity, policy, frame_seed, *runtime, control,
            ),
            Self::Borrowed { resources, held_bytes, auxiliary, canvas_sampling } => {
                let auxiliary = auxiliary.auxiliary_for(graph, base.extent())?;
                let projected = project_effect_graph(
                    graph,
                    mondrian_effects::IDENTITY_AFFINE,
                    *canvas_sampling,
                );
                let graph = projected.as_ref().unwrap_or(graph);
                resources.execute_compiled_input_pass_f32_owned_with_auxiliary(
                    base,
                    graph,
                    opacity,
                    policy,
                    frame_seed,
                    float_bytes([*held_bytes, live_bytes])?,
                    auxiliary,
                    control,
                )
            }
        }
    }
}

/// Grow only pixel storage. Count the old and replacement allocations together
/// before allocation, then check actual capacity before retiring the old buffer.
pub(super) fn fill_float_buffer(
    buffer: &mut Vec<[f32; 4]>,
    pixels: usize,
    value: [f32; 4],
    other_live_bytes: usize,
    execution: &mut FloatGraphExecution<'_, '_, '_>,
) -> Result<(), EffectFloatExecutionError> {
    reserve_float_buffer(buffer, pixels, other_live_bytes, execution)?;
    buffer.resize(pixels, value);
    buffer.fill(value);
    Ok(())
}

pub(super) fn reserve_float_buffer(
    buffer: &mut Vec<[f32; 4]>,
    pixels: usize,
    other_live_bytes: usize,
    execution: &mut FloatGraphExecution<'_, '_, '_>,
) -> Result<(), EffectFloatExecutionError> {
    let old = float_pixel_bytes(buffer.capacity())?;
    if buffer.capacity() < pixels {
        execution.admit(float_bytes([
            other_live_bytes,
            old,
            float_pixel_bytes(pixels)?,
        ])?)?;
        let replacement = Vec::with_capacity(pixels);
        execution.admit(float_bytes([
            other_live_bytes,
            old,
            float_pixel_bytes(replacement.capacity())?,
        ])?)?;
        *buffer = replacement;
    } else {
        execution.admit(float_bytes([other_live_bytes, old])?)?;
    }
    Ok(())
}

/// Composite prepared, color-adapted input elements through the waiting native
/// invocation's original processor bank, Control and read-only worker lease.
/// No Session, color cache, worker pool or Timeline representation is created.
///
/// `held_bytes` covers all still-live source/work backing already owned by the
/// caller. This call adds its actual pixel buffers and canvas capacities. Source
/// resolution remains the original Control's capability; callers must provide
/// the original Clip scopes through `inputs` when their graphs need rebinding.
/// Missing or mismatched input bindings remain errors, never identity fallbacks.
#[allow(clippy::too_many_arguments)]
pub fn composite_timeline_input_f32_with_resources(
    width: u32,
    height: u32,
    elements: &[TimelineCompositeElement<'_>],
    options: TimelineCompositeOptions,
    sampling: mondrian_core::ImageSampling,
    working_color_space: WorkingColorSpace,
    cpu: &TimelineCpuVisualExecutionLease,
    resources: &mut EffectProcessorResources<'_>,
    held_bytes: usize,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<WorkingRgbaF32Frame, TimelineCompositeError> {
    composite_timeline_input_f32_with_resources_and_auxiliary(
        width,
        height,
        elements,
        options,
        sampling,
        working_color_space,
        cpu,
        resources,
        held_bytes,
        &[],
        control,
        inputs,
    )
}

/// Borrowed compositor entry for a graph that reads invocation-owned auxiliary
/// rasters. `auxiliary` uses the same graph/primary-extent/occurrence matching
/// contract as the Resident runtime, and remains owned by the caller for the
/// complete invocation. No auxiliary cache or identity is created here.
#[allow(clippy::too_many_arguments)]
pub fn composite_timeline_input_f32_with_resources_and_auxiliary<'aux>(
    width: u32,
    height: u32,
    elements: &[TimelineCompositeElement<'_>],
    options: TimelineCompositeOptions,
    sampling: mondrian_core::ImageSampling,
    working_color_space: WorkingColorSpace,
    cpu: &TimelineCpuVisualExecutionLease,
    resources: &mut EffectProcessorResources<'_>,
    held_bytes: usize,
    auxiliary: &'aux [TimelineAuxiliaryInputs<'aux>],
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<WorkingRgbaF32Frame, TimelineCompositeError> {
    composite_borrowed(
        FloatCanvas::Clear {
            extent: mondrian_effects::EffectFrameExtent::new(width, height),
            options,
            sampling,
        },
        elements,
        working_color_space,
        cpu,
        resources,
        held_bytes,
        auxiliary,
        control,
        inputs,
    )
}

/// Composite canonical endpoint elements over an already evaluated lower stack.
/// `held_bytes` includes the borrowed backdrop and all still-live parent/work
/// backing. The backdrop is copied only into the endpoint's mutable canvas;
/// its Effects are not re-executed and its value format is preserved.
#[allow(clippy::too_many_arguments)]
pub fn composite_timeline_input_f32_over_with_resources(
    backdrop: EffectFloatFrameView<'_>,
    elements: &[TimelineCompositeElement<'_>],
    working_color_space: WorkingColorSpace,
    cpu: &TimelineCpuVisualExecutionLease,
    resources: &mut EffectProcessorResources<'_>,
    held_bytes: usize,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<WorkingRgbaF32Frame, TimelineCompositeError> {
    composite_timeline_input_f32_over_with_resources_and_auxiliary(
        backdrop,
        elements,
        working_color_space,
        cpu,
        resources,
        held_bytes,
        &[],
        control,
        inputs,
    )
}

/// Over-composite entry for a graph that reads invocation-owned auxiliary
/// rasters. See [`composite_timeline_input_f32_with_resources_and_auxiliary`].
#[allow(clippy::too_many_arguments)]
pub fn composite_timeline_input_f32_over_with_resources_and_auxiliary<'aux>(
    backdrop: EffectFloatFrameView<'_>,
    elements: &[TimelineCompositeElement<'_>],
    working_color_space: WorkingColorSpace,
    cpu: &TimelineCpuVisualExecutionLease,
    resources: &mut EffectProcessorResources<'_>,
    held_bytes: usize,
    auxiliary: &'aux [TimelineAuxiliaryInputs<'aux>],
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<WorkingRgbaF32Frame, TimelineCompositeError> {
    composite_borrowed(
        FloatCanvas::Over(backdrop),
        elements,
        working_color_space,
        cpu,
        resources,
        held_bytes,
        auxiliary,
        control,
        inputs,
    )
}

// Keep validation, feedback admission and resource accounting identical for
// the lower stack and a transition endpoint composited over that stack.
fn composite_borrowed<'aux>(
    start: FloatCanvas<'_>,
    elements: &[TimelineCompositeElement<'_>],
    working_color_space: WorkingColorSpace,
    cpu: &TimelineCpuVisualExecutionLease,
    resources: &mut EffectProcessorResources<'_>,
    held_bytes: usize,
    auxiliary: &'aux [TimelineAuxiliaryInputs<'aux>],
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<WorkingRgbaF32Frame, TimelineCompositeError> {
    timeline_processor_checkpoint(control)?;
    validate_timeline_media_frame_contracts(elements, working_color_space, control)?;
    admit_composite_feedback(elements, control)?;
    let canvas_sampling = match &start {
        FloatCanvas::Clear { sampling, .. } => *sampling,
        FloatCanvas::Over(base) => base.sampling(),
    };
    composite_float_elements(
        start,
        elements,
        working_color_space,
        &mut FloatCompositeBuffers::default(),
        &cpu.inline_input_work(),
        &mut FloatGraphExecution::Borrowed {
            resources,
            held_bytes,
            auxiliary: TimelineAuxiliaryInvocation::new(auxiliary),
            canvas_sampling,
        },
        &mut TimelineCompositeExecutionDiagnostics::default(),
        control,
        inputs,
        None,
    )
    .map_err(Into::into)
}
