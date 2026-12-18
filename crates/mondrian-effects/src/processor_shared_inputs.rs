//! Complete input values shared by named siblings during one processor call.
use super::*;
use crate::{EffectFrameTileF32, EffectTemporalExecutionError};
use std::result::Result;

#[cfg(test)]
#[path = "processor_shared_inputs_tests.rs"]
mod tests;

struct Entry {
    source: EffectProcessorSharedInput,
    image: EffectProcessorInputImage,
    // None is an active dependency, not an absent image or a cached failure.
    value: Option<EffectFrameTileF32>,
}

pub(super) struct SharedInputs {
    scope: Option<Arc<dyn std::any::Any + Send + Sync>>,
    binding: Option<EffectProcessorNamedInputBinding>,
    entries: Vec<Entry>,
    pixel_bytes: usize,
}

impl SharedInputs {
    pub(super) fn new(control: &EffectProcessorControl<'_>) -> Self {
        Self {
            scope: control.input_scope.as_ref().map(|scope| scope.owner.clone()),
            binding: match &control.input_binding {
                Some(ProcessorInputBinding::Named(binding)) => Some(binding.clone()),
                _ => None,
            },
            entries: Vec::new(),
            pixel_bytes: 0,
        }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Entry>() + self.pixel_bytes
    }
}

impl std::fmt::Debug for SharedInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedInputs")
            .field("values", &self.entries.len())
            .field("retained_bytes", &self.retained_bytes())
            .finish_non_exhaustive()
    }
}

fn unavailable(reason: &str) -> EffectTemporalExecutionError {
    crate::EffectExecutionError::InputUnavailable { reason: reason.into() }.into()
}

fn checkpoint(
    control: &mut EffectProcessorControl<'_>,
) -> Result<(), EffectTemporalExecutionError> {
    control.check().map_err(|_| {
        crate::EffectExecutionError::CustomProcessorStopped {
            reason: control.stop_reason().unwrap_or(EffectProcessorStopReason::Canceled),
        }
        .into()
    })
}

fn sum(a: usize, b: usize) -> Result<usize, EffectTemporalExecutionError> {
    a.checked_add(b).ok_or(EffectTemporalExecutionError::SourceCoverageSizeOverflow)
}

impl EffectProcessorResources<'_> {
    pub(super) fn shared_input_growth(&self) -> usize {
        self.bank
            .shared_inputs
            .as_ref()
            .map_or(0, SharedInputs::retained_bytes)
            .checked_sub(self.shared_input_base_bytes)
            .expect("active input values cannot leave their enclosing invocation")
    }

    fn admit_shared(&mut self, bytes: usize) -> Result<(), EffectTemporalExecutionError> {
        self.acquire_transient(bytes).map_err(|error| {
            EffectTemporalExecutionError::WorkingSetBudgetExceeded {
                required_bytes: error.required_bytes,
                budget_bytes: error.available_bytes,
            }
        })
    }

    /// Execute one complete shared dependency on the original bank, then lend
    /// its pixels to a sibling's work. The active host scope and compiled
    /// binding authorize the selected producer and its exact image contract.
    ///
    /// `held_bytes` excludes the shared value and all bank-owned dependencies.
    /// Only a miss borrows the original source service to prepare its recipe.
    /// The service admits sources before allocation; its loan returns before DSP.
    /// Results must have unique owned backing; borrowed/aliased source values
    /// are not a transfer of a newly materialized dependency to this bank.
    ///
    /// The callback receives a view, never an owned handle that can survive the
    /// call. Values and dependency metadata retire at the owning named call's exit,
    /// including error, cancellation and unwind. This is not Session retention.
    pub fn with_shared_input_f32<S: std::any::Any + Send + Sync, T>(
        &mut self,
        scope: &Arc<S>,
        source: EffectProcessorSharedInput,
        image: EffectProcessorInputImage,
        held_bytes: usize,
        control: &mut EffectProcessorControl<'_>,
        run: impl FnOnce(
            crate::EffectFloatFrameView<'_>,
            &mut Self,
            &mut EffectProcessorControl<'_>,
        ) -> Result<T, EffectTemporalExecutionError>,
    ) -> Result<T, EffectTemporalExecutionError> {
        checkpoint(control)?;
        if !control.input_scope::<S>().is_some_and(|active| Arc::ptr_eq(&active, scope))
            || !control.resolves_named_processor_inputs()
        {
            return Err(unavailable(
                "shared input is outside its original named invocation",
            ));
        }
        let Some(ProcessorInputBinding::Named(binding)) = control.input_binding.as_ref() else {
            return Err(unavailable("shared input has no original named binding"));
        };
        let binding = binding.clone();
        if image.format.precision() != crate::EffectWorkingPrecision::Float32
            || image.roi != image.extent.full_frame_roi()
        {
            return Err(unavailable(
                "shared input requires its complete Float32 image",
            ));
        }
        let scope: Arc<dyn std::any::Any + Send + Sync> = scope.clone();
        let values = self
            .bank
            .shared_inputs
            .as_ref()
            .ok_or_else(|| unavailable("shared input has no active resource owner"))?;
        if !values.scope.as_ref().is_some_and(|owner| Arc::ptr_eq(owner, &scope))
            || !values.binding.as_ref().is_some_and(|owner| owner.shares_origin(&binding))
        {
            return Err(unavailable(
                "shared input belongs to another named call's scope or origin",
            ));
        }
        let found = values
            .entries
            .iter()
            .position(|entry| entry.source == source && entry.image == image);
        let tile = if let Some(index) = found {
            let tile = values.entries[index]
                .value
                .as_ref()
                .ok_or_else(|| unavailable("shared input dependency is recursive"))?
                .clone();
            self.admit_shared(held_bytes)?;
            tile
        } else {
            let growth = if values.entries.len() == values.entries.capacity() {
                std::mem::size_of::<Entry>()
            } else {
                0
            };
            let arc_bytes = EffectFrameTileF32::backing_owner_bytes();
            self.admit_shared(sum(sum(held_bytes, growth)?, arc_bytes)?)?;
            let values = self.bank.shared_inputs.as_mut().unwrap();
            values
                .entries
                .try_reserve_exact(1)
                .map_err(|_| unavailable("shared input dependency storage allocation failed"))?;
            let index = values.entries.len();
            values.entries.push(Entry { source, image, value: None });
            // Reserve the result's Arc owner before upstream DSP. Its Vec pixels
            // remain covered by the prepared work's existing allocation grants.
            let active = self.active_bytes;
            self.active_bytes = sum(active, arc_bytes)?;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let deadline = control
                    .deadline()
                    .ok_or_else(|| unavailable("shared input has no original input deadline"))?;
                let mut admitted = 0;
                let preparation = control.prepare_processor_input(
                    ProcessorInputSelection::Shared(source),
                    EffectProcessorInputRequest {
                        time: image.time,
                        frame_extent: image.extent,
                        region: EffectProcessorInputRegion::FullFrame,
                        format: image.format,
                        sampling: image.sampling,
                        deadline,
                    },
                    &mut |bytes| {
                        self.admit_shared(sum(held_bytes, bytes)?)?;
                        admitted = admitted.max(bytes);
                        Ok(())
                    },
                )?;
                let prepared = preparation.prepare(self, held_bytes, admitted, control)?;
                if prepared.image() != Some(image) {
                    return Err(unavailable("shared input recipe changed its image"));
                }
                let tile = prepared.execute(self, held_bytes, control)?;
                checkpoint(control)?;
                if tile.time() != image.time
                    || tile.frame_extent() != image.extent
                    || tile.sampling() != image.sampling
                    || tile.format() != image.format
                    || tile.roi() != image.roi
                    || !tile.owns_unique_backing()
                {
                    return Err(unavailable(
                        "shared input returned a different or aliased image",
                    ));
                }
                Ok(tile)
            }));
            self.active_bytes = active;
            let tile = match result {
                Ok(Ok(tile)) => tile,
                failure => {
                    self.bank.shared_inputs.as_mut().unwrap().entries.remove(index);
                    return match failure {
                        Ok(Err(error)) => Err(error),
                        Err(payload) => std::panic::resume_unwind(payload),
                        Ok(Ok(_)) => unreachable!(),
                    };
                }
            };
            let bytes = sum(tile.retained_bytes(), arc_bytes)?;
            if let Err(error) = self.admit_shared(sum(held_bytes, bytes)?) {
                self.bank.shared_inputs.as_mut().unwrap().entries.remove(index);
                return Err(error);
            }
            let values = self.bank.shared_inputs.as_mut().unwrap();
            values.pixel_bytes = sum(values.pixel_bytes, bytes)?;
            values.entries[index].value = Some(tile.clone());
            tile
        };
        let result = run(
            crate::EffectFloatFrameView::new(
                image.extent,
                image.format,
                image.sampling,
                tile.pixels(),
            ),
            self,
            control,
        );
        checkpoint(control)?;
        result
    }
}
