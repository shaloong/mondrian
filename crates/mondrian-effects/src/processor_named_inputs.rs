//! Invocation addresses for compiler-bound named inputs, separate from Clip prefixes.

use super::*;
use std::num::NonZeroU16;

/// Stack-borrowed invocation trace. It owns no instance and allocates no heap;
/// the existing bank remains the exclusive resource owner.
pub(super) struct ActiveNamedCall<'a> {
    occurrence: EffectProcessorOccurrenceId,
    parent: Option<&'a ActiveNamedCall<'a>>,
}

#[cfg(test)]
#[path = "processor_named_input_tests.rs"]
mod tests;

/// Author clock shared by one provider's named image inputs. Source retime is
/// applied by the original source scheduler after this author-time selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EffectProcessorInputClock {
    Clip,
    Sequence,
}

/// Immutable input-layout proof retained by one compiled host occurrence.
/// Slot numbers address that exact layout; they are not plugin clip names,
/// Definition stage ordinals, or a second source/parameter store.
#[derive(Clone)]
pub struct EffectProcessorNamedInputBinding {
    occurrence: EffectProcessorOccurrenceId,
    slots: NonZeroU16,
    clock: EffectProcessorInputClock,
    alpha_formats: crate::ColorFrameAlphaFormats,
    origin: Arc<()>,
}

impl std::fmt::Debug for EffectProcessorNamedInputBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectProcessorNamedInputBinding")
            .field("occurrence", &self.occurrence)
            .field("slots", &self.slots)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl EffectProcessorNamedInputBinding {
    pub(crate) fn new(
        occurrence: EffectProcessorOccurrenceId,
        slots: NonZeroU16,
        clock: EffectProcessorInputClock,
        alpha_formats: crate::ColorFrameAlphaFormats,
    ) -> Self {
        Self {
            occurrence,
            slots,
            clock,
            alpha_formats,
            origin: Arc::new(()),
        }
    }

    pub const fn occurrence_id(&self) -> EffectProcessorOccurrenceId {
        self.occurrence
    }
    pub const fn slot_count(&self) -> NonZeroU16 {
        self.slots
    }
    pub const fn clock(&self) -> EffectProcessorInputClock {
        self.clock
    }

    pub const fn alpha_formats(&self) -> crate::ColorFrameAlphaFormats {
        self.alpha_formats
    }

    /// Value equality of IDs/count/clock is insufficient as compiler provenance.
    pub fn shares_origin(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.origin, &other.origin)
    }

    pub(crate) fn admits(&self, request: EffectFloatProcessorPreparation, slot: u16) -> bool {
        self.admits_call(request) && slot < self.slots.get()
    }

    pub(super) fn admits_call(&self, request: EffectFloatProcessorPreparation) -> bool {
        self.occurrence == request.occurrence_id
            && request.input_role == EffectFloatProcessorInputRole::NamedImages(self.slots)
            && (self.occurrence.kind() != EffectProcessorOccurrenceKind::VideoTransition
                || self.clock == EffectProcessorInputClock::Sequence)
    }
}

/// Execute output staging through the same role dispatcher and residency bank
/// as ordinary compiled Effect nodes. This has no output cache or second owner.
#[allow(clippy::too_many_arguments)]
fn execute_named_on_bank(
    scope: &mut FloatProcessorExecution<'_>,
    mut output: crate::EffectFloatFrame,
    binding: &crate::CustomEffectProcessorBinding,
    key: &str,
    params: &serde_json::Value,
    frame_seed: i64,
    caller_owned_bytes: usize,
    control: &mut EffectProcessorControl<'_>,
) -> std::result::Result<(crate::EffectFloatFrame, usize), crate::EffectFloatExecutionError> {
    control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
        reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
    })?;
    if !matches!(
        binding.input_role(),
        EffectFloatProcessorInputRole::NamedImages(_)
    ) {
        return Err(crate::EffectFloatExecutionError::CustomProcessor(
            crate::EffectExecutionError::InputUnavailable {
                reason: "processor has no compiled named layout".into(),
            },
        ));
    }
    // The canonical dispatcher installs/checks this exact layout for both
    // graph sources and explicit named calls. Keep one bank and fault boundary.
    let peak = crate::adjustment::apply_bound_float_processor_for_role(
        &mut output,
        binding.input_role(),
        key,
        params,
        binding,
        frame_seed,
        Some(scope),
        caller_owned_bytes,
        control,
    )
    .map_err(crate::EffectFloatExecutionError::CustomProcessor)?;
    Ok((output, peak))
}

impl crate::EffectExecutionSession {
    /// Consume unpublished named-provider output staging on this Session's
    /// original bank. `other_live_bytes` excludes this transferred output; its
    /// actual capacity is added here. Original source/stop capabilities stay on
    /// Control. A source service must validate the compiler origin and scope.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_named_processor_f32_owned(
        &mut self,
        output: crate::EffectFloatFrame,
        binding: &crate::CustomEffectProcessorBinding,
        key: &str,
        params: &serde_json::Value,
        frame_seed: i64,
        other_live_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        let owned = other_live_bytes.checked_add(output.retained_bytes()).ok_or(
            crate::EffectFloatExecutionError::FrameContract(
                crate::EffectFloatFrameError::ExtentOverflow,
            ),
        )?;
        let result = execute_named_on_bank(
            &mut self.processor_execution(),
            output,
            binding,
            key,
            params,
            frame_seed,
            owned,
            control,
        )
        .map(|(output, _)| output);
        crate::execution::finish_scalar_attempt(self, control, result)
    }
}

impl EffectProcessorResources<'_> {
    /// The same named provider execution inside an enclosing invocation. Held
    /// bytes are the complete extra backing, including transferred output when
    /// not already charged by the parent. No new Session or retention rule.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_named_processor_f32_owned(
        &mut self,
        output: crate::EffectFloatFrame,
        binding: &crate::CustomEffectProcessorBinding,
        key: &str,
        params: &serde_json::Value,
        frame_seed: i64,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
    ) -> std::result::Result<crate::EffectFloatFrame, crate::EffectFloatExecutionError> {
        control.check().map_err(|_| crate::EffectFloatExecutionError::Stopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        })?;
        self.acquire_transient(held_bytes).map_err(|refusal| {
            crate::EffectFloatExecutionError::WorkingSetBudgetExceeded {
                required_bytes: refusal.required_bytes,
                budget_bytes: refusal.available_bytes,
            }
        })?;
        let shared = self.shared_input_growth();
        let mut scope = FloatProcessorExecution {
            bank: self.bank,
            working_bytes: self.available_bytes - self.active_bytes - shared,
            retention_limits: self.retention_limits,
            feedback_base_bytes: control.feedback_retained_bytes(),
        };
        let result = execute_named_on_bank(
            &mut scope, output, binding, key, params, frame_seed, held_bytes, control,
        );
        if let Ok((_, peak)) = &result {
            self.peak_bytes = self.peak_bytes.max(
                self.active_bytes
                    .saturating_add(shared)
                    .saturating_add(held_bytes)
                    .saturating_add(*peak),
            );
        }
        let stopped = if result.is_ok() {
            control.checkpoint().err()
        } else {
            control.stop_reason()
        };
        if let Some(reason) = stopped {
            return Err(crate::EffectFloatExecutionError::Stopped { reason });
        }
        result.map(|(output, _)| output)
    }
}

#[derive(Clone)]
pub(super) enum ProcessorInputBinding {
    Definition(crate::CompiledEffectStageBinding),
    Named(EffectProcessorNamedInputBinding),
}

#[derive(Clone, Copy)]
pub(super) enum ProcessorInputSelection {
    Definition,
    Named(u16),
    Shared(EffectProcessorSharedInput),
}

/// Producer selection for a complete image shared within one named invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectProcessorSharedInput {
    /// One host dependency common to the invocation, such as a Transition backdrop.
    Common,
    /// A bound slot identifying the producer. Slots with the same producer can
    /// share by selecting the same representative slot.
    Slot(u16),
}

impl EffectProcessorControl<'_> {
    pub(crate) fn named_occurrence_is_active(
        &self,
        occurrence: EffectProcessorOccurrenceId,
    ) -> bool {
        let mut cursor = self.active_named_call;
        while let Some(call) = cursor {
            if call.occurrence == occurrence {
                return true;
            }
            cursor = call.parent;
        }
        false
    }

    pub(crate) fn with_named_processor_call<T>(
        &mut self,
        occurrence: EffectProcessorOccurrenceId,
        run: impl FnOnce(&mut EffectProcessorControl<'_>) -> T,
    ) -> T {
        let call = ActiveNamedCall { occurrence, parent: self.active_named_call };
        self.with_borrowed_capabilities(None, None, Some(&call), None, run)
    }

    pub(crate) fn with_named_input_binding<T>(
        &mut self,
        binding: EffectProcessorNamedInputBinding,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.input_binding.replace(ProcessorInputBinding::Named(binding));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(self)));
        self.input_binding = previous;
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// True only during an actual named-image bank invocation, independently of
    /// the older direct Definition-input capability.
    pub fn resolves_named_processor_inputs(&self) -> bool {
        match (&self.input_binding, self.current_occurrence) {
            (Some(ProcessorInputBinding::Named(binding)), Some((request, _))) => {
                self.input_service.is_some() && binding.admits(request, 0)
            }
            _ => false,
        }
    }
}
