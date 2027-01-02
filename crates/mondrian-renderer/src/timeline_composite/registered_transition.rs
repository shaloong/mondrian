//! Ordered named-provider execution. The incoming stack is one immutable value,
//! shared by both endpoint inputs; the provider's completed output replaces it.

use super::*;
use mondrian_core::TimelineTime;
use mondrian_effects::{
    EffectFloatFrame, EffectFloatFrameView, EffectProcessorNamedInputBinding,
    PreparedVideoTransitionEvaluator,
};

/// An already lowered occurrence from the original frozen author program.
/// Parameters, exact Sequence time and seed belong to that frame's evaluation.
#[derive(Debug, Clone)]
pub struct TimelineRegisteredTransitionLayer<'a> {
    pub evaluator: &'a PreparedVideoTransitionEvaluator,
    pub params: &'a serde_json::Value,
    pub sequence_time: TimelineTime,
    pub frame_seed: i64,
    /// Explicit staging representation admitted by the provider's alpha contract.
    pub output_alpha: ColorFrameAlpha,
    /// Runtime frame facts, attached only to deferred original-job work.
    pub source_context: Option<Arc<crate::PreparedVisualFrameSourceContext>>,
}

/// Invocation-local named-input scope, installed on the original Control.
/// A source service must validate compiler provenance and requested time before
/// using this backdrop. A historical request needs its actual historical stack;
/// this value must never stand in for another time or survive the invocation.
#[derive(Debug)]
pub struct TimelineTransitionInputScope {
    binding: EffectProcessorNamedInputBinding,
    sequence_time: TimelineTime,
    working_space: WorkingColorSpace,
    backdrop: EffectFloatFrame,
    source_context: Option<Arc<crate::PreparedVisualFrameSourceContext>>,
    // A real nested compositor invocation may reenter its admitting source
    // service. A weak edge proves that call lineage without retaining pixels
    // beyond the parent's lifetime or creating a second invocation authority.
    admitting_parent: Option<std::sync::Weak<TimelineTransitionInputScope>>,
}

impl TimelineTransitionInputScope {
    /// Frozen frame owning this invocation, when materialized on demand.
    pub fn source_context(&self) -> Option<&Arc<crate::PreparedVisualFrameSourceContext>> {
        self.source_context.as_ref()
    }

    pub fn binding(&self) -> &EffectProcessorNamedInputBinding {
        &self.binding
    }
    pub fn sequence_time(&self) -> TimelineTime {
        self.sequence_time
    }
    /// Concrete RGB meaning of the incoming stack's SceneLinearRgb value.
    pub fn working_color_space(&self) -> WorkingColorSpace {
        self.working_space
    }

    pub(crate) fn is_within_invocation(
        &self,
        binding: &EffectProcessorNamedInputBinding,
        sequence_time: TimelineTime,
        working_space: WorkingColorSpace,
    ) -> bool {
        let matches = |scope: &Self| {
            scope.binding.shares_origin(binding)
                && scope.sequence_time == sequence_time
                && scope.working_space == working_space
        };
        if matches(self) {
            return true;
        }
        let mut parent = self.admitting_parent.as_ref().and_then(std::sync::Weak::upgrade);
        while let Some(scope) = parent {
            if matches(&scope) {
                return true;
            }
            parent = scope.admitting_parent.as_ref().and_then(std::sync::Weak::upgrade);
        }
        false
    }
    /// The same allocation is visible to both endpoints. Its association and HDR
    /// values are preserved; no coverage materialization or alpha relabel occurs.
    pub fn backdrop(
        &self,
        binding: &EffectProcessorNamedInputBinding,
        requested_time: TimelineTime,
    ) -> Result<EffectFloatFrameView<'_>, EffectExecutionError> {
        if !binding.shares_origin(&self.binding) || requested_time != self.sequence_time {
            return Err(EffectExecutionError::InputUnavailable {
                reason:
                    "Transition backdrop belongs to another compiled occurrence or Sequence time"
                        .into(),
            });
        }
        Ok(self.backdrop.view())
    }

    pub(super) const fn allocation_bytes() -> usize {
        std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>()
    }
}

pub(super) fn byte_admission(
    layer: &TimelineRegisteredTransitionLayer<'_>,
) -> EffectExecutionAdmissionError {
    EffectExecutionAdmissionError::NamedProcessorModeNotAdmitted {
        occurrence_id: layer
            .evaluator
            .binding()
            .author_occurrence_id()
            .expect("prepared Transition owner"),
        backend: EffectProcessingBackend::Cpu,
        precision: EffectWorkingPrecision::NormalizedU8,
        admitted: mondrian_effects::EffectExecutionModes::CPU_F32,
    }
}

pub(super) fn execute(
    layer: &TimelineRegisteredTransitionLayer<'_>,
    backdrop: EffectFloatFrame,
    working_space: WorkingColorSpace,
    scratch_bytes: usize,
    graphs: &mut FloatGraphExecution<'_, '_, '_>,
    control: &mut mondrian_effects::EffectProcessorControl<'_>,
    inputs: Option<&mut crate::TimelineProcessorInputExecution<'_>>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    let unavailable = |reason| {
        EffectFloatExecutionError::CustomProcessor(EffectExecutionError::InputUnavailable {
            reason,
        })
    };
    layer
        .evaluator
        .check_runtime_availability()
        .map_err(|error| unavailable(error.to_string()))?;
    let binding = layer.evaluator.binding();
    if !binding.alpha_contract().admits_named_output(layer.output_alpha) {
        return Err(unavailable(
            "Transition staging alpha is not admitted by its provider".into(),
        ));
    }
    let named = binding
        .named_inputs()
        .ok_or_else(|| unavailable("Transition has no compiled named layout".into()))?;
    let pixels = backdrop.pixels().len();
    let live = float_bytes([
        scratch_bytes,
        backdrop.retained_bytes(),
        TimelineTransitionInputScope::allocation_bytes(),
    ])?;
    // Admit the incoming value, scope allocation and replacement together, before
    // allocating. Original bank accounting adds provider/native storage later.
    graphs.admit(float_bytes([live, float_pixel_bytes(pixels)?])?)?;
    let extent = backdrop.extent();
    let sampling = backdrop.sampling();
    let scope = Arc::new(TimelineTransitionInputScope {
        binding: named.clone(),
        sequence_time: layer.sequence_time,
        working_space,
        backdrop,
        source_context: layer.source_context.clone(),
        admitting_parent: control
            .input_scope::<TimelineTransitionInputScope>()
            .as_ref()
            .map(Arc::downgrade),
    });
    let mut staging = Vec::with_capacity(pixels);
    graphs.admit(float_bytes([live, float_pixel_bytes(staging.capacity())?])?)?;
    let initial = if layer.output_alpha == ColorFrameAlpha::Opaque {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [0.0; 4]
    };
    while staging.len() < pixels {
        timeline_processor_checkpoint(control)?;
        staging.resize((staging.len() + 4096).min(pixels), initial);
    }
    let output = EffectFloatFrame::from_pixels_controlled(
        extent,
        scene_linear_float_format(layer.output_alpha),
        sampling,
        staging,
        &mut || timeline_processor_checkpoint(control),
    )?;
    let run = |control: &mut mondrian_effects::EffectProcessorControl<'_>| {
        control.with_input_scope(scope, |control| graphs.named(output, layer, live, control))
    };
    if let Some(inputs) = inputs {
        inputs
            .with_transition_inputs(named, layer.sequence_time, working_space, control, run)
            .map_err(|error| match error {
                mondrian_effects::EffectTemporalExecutionError::CustomProcessor(error) => {
                    EffectFloatExecutionError::CustomProcessor(error)
                }
                mondrian_effects::EffectTemporalExecutionError::Canceled => {
                    EffectFloatExecutionError::CustomProcessor(
                        EffectExecutionError::CustomProcessorStopped {
                            reason: mondrian_effects::EffectProcessorStopReason::Canceled,
                        },
                    )
                }
                error => unavailable(error.to_string()),
            })?
    } else {
        run(control)
    }
}
