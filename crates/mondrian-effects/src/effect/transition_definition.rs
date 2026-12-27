//! Registered Transition compilation. Author values remain in the original
//! immutable Flat snapshot; native instances remain in the existing bank.

use super::*;
use mondrian_core::timeline_data::{
    FlatTransitionProgress, FlatVideoTransitionDefinition, FlatVideoTransitionDefinitionSnapshot,
};
use mondrian_core::VideoTransitionId;

#[cfg(test)]
mod tests;

/// Frame-local facts supplied by the original Sequence/endpoint compiler.
#[derive(Debug, Clone, Copy)]
pub struct EffectTransitionEvalContext {
    pub effect: EffectEvalContext,
    /// Exact original author progress, never an independently animated parameter.
    pub progress: FlatTransitionProgress,
    /// Each complete input producer's nominal half-open frame range in the
    /// same Sequence clock. This metadata does not authorize pixels or prove
    /// absence outside it; the original producer resolves each actual request.
    pub input_ranges: [TimelineTimeRange; 2],
}

/// Lower one immutable Transition's original parameter state and frame facts.
/// A provider error describes invalid author inputs; a panic quarantines the
/// original registered definition generation according to its existing policy.
pub type EffectTransitionRenderParamsBuilder = Arc<
    dyn Fn(
            &FlatVideoTransitionDefinitionSnapshot,
            EffectTransitionEvalContext,
        ) -> Result<serde_json::Value, String>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub(super) struct TransitionFactory {
    params: EffectTransitionRenderParamsBuilder,
    processor: Arc<dyn crate::EffectFloatProcessorFactory>,
    pub(super) retained_resource_bytes: usize,
    // Assigned once when this definition generation enters the original registry.
    pub(super) revision: u64,
}

impl EffectDefinition {
    /// Bind a two-image Transition in this same definition registry. It cannot
    /// be instantiated or compiled as a Clip EffectNode.
    /// `retained_resource_bytes` charges immutable resources captured by the
    /// parameter builder and processor factory, excluding the definition's own
    /// schema and contextual initializer. Native instances belong to the bank.
    pub fn with_video_transition_processor_factory(
        mut self,
        params: EffectTransitionRenderParamsBuilder,
        processor: Arc<dyn crate::EffectFloatProcessorFactory>,
        retained_resource_bytes: usize,
    ) -> Self {
        self.evaluator_factory = Some(EffectEvaluatorFactory::Transition(TransitionFactory {
            params,
            processor,
            retained_resource_bytes,
            revision: 0,
        }));
        self
    }

    pub fn supports_video_transition_evaluation(&self) -> bool {
        matches!(
            self.evaluator_factory,
            Some(EffectEvaluatorFactory::Transition(_))
        ) && self.has_visible_execution_contract()
    }

    pub(super) fn validate_transition_factory(&self) -> Result<(), EffectDefinitionError> {
        let Some(EffectEvaluatorFactory::Transition(factory)) = &self.evaluator_factory else {
            return Ok(());
        };
        let processor = &factory.processor;
        if processor.occurrence_kind() != crate::EffectProcessorOccurrenceKind::VideoTransition
            || !matches!(processor.input_role(), crate::EffectFloatProcessorInputRole::NamedImages(slots) if slots.get() == 2)
            || !processor.requires_input_service()
            || !processor.alpha_contract().is_valid_named()
            || self.execution_contract.execution_modes != crate::EffectExecutionModes::CPU_F32
            || self.execution_contract.state_model != crate::EffectStateModel::Stateless
            || self.execution_contract.resource_lifetime != crate::EffectResourceLifetime::Frame
            || self.color_domain_contract != EffectColorDomainContract::SCENE_LINEAR
        {
            return Err(EffectDefinitionError::InvalidExecutionContract {
                effect_key: self.key.clone(),
                reason: "Transition requires its two named Sequence images, explicit Float32 alpha contract and frame-owned scene-linear CPU execution".into(),
            });
        }
        Ok(())
    }
}

/// Immutable metadata from the original registry for Sequence Transition
/// browsers. Clip effect lists intentionally retain their separate family.
/// This query never instantiates author properties or native processors.
pub fn video_transition_library_definitions() -> Vec<Arc<EffectDefinition>> {
    let registry = effect_registry().read().unwrap_or_else(|error| error.into_inner());
    let mut definitions = registry
        .values()
        .filter(|definition| definition.supports_video_transition_evaluation())
        .cloned()
        .collect::<Vec<_>>();
    definitions.sort_by(|left, right| {
        left.display_name()
            .cmp(right.display_name())
            .then_with(|| left.key().cmp(right.key()))
    });
    definitions
}

/// Materialize the existing Flat author shape, including contextual defaults.
/// Timeline insertion still owns endpoints, range, transactions and history.
pub fn instantiate_video_transition_definition(
    definition_key: &str,
    geometry: Option<EffectProjectGeometry>,
) -> Result<FlatVideoTransitionDefinitionSnapshot, EffectInstantiationError> {
    let definition = effect_definition_by_key(definition_key).ok_or_else(|| {
        EffectInstantiationError::DefinitionUnavailable { effect_key: definition_key.to_owned() }
    })?;
    if !definition.supports_video_transition_evaluation() {
        return Err(EffectInstantiationError::DefinitionNotAuthorable {
            effect_key: definition_key.to_owned(),
        });
    }
    let (properties, params) = definition.instantiate_author_state(geometry)?;
    Ok(FlatVideoTransitionDefinitionSnapshot {
        definition: FlatVideoTransitionDefinition::External {
            definition_id: definition_key.to_owned(),
        },
        properties,
        params,
    })
}

/// Immutable executable binding of one real Transition occurrence. This is
/// neither a native instance nor an additional author/parameter authority.
#[derive(Clone)]
pub struct PreparedVideoTransitionEvaluator {
    definition: Arc<EffectDefinition>,
    author: Arc<FlatVideoTransitionDefinitionSnapshot>,
    binding: CustomEffectProcessorBinding,
    transition_id: VideoTransitionId,
}

impl std::fmt::Debug for PreparedVideoTransitionEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedVideoTransitionEvaluator")
            .field("definition_key", &self.definition.key())
            .field("transition_id", &self.transition_id)
            .field("factory_revision", &self.binding.revision())
            .finish_non_exhaustive()
    }
}

impl PreparedVideoTransitionEvaluator {
    /// Whether the Transition definition and its selected provider permit distinct CPU owners.
    pub fn permits_independent_cpu_owners(&self) -> bool {
        let contract = self.definition.execution_contract();
        contract.state_model == crate::EffectStateModel::Stateless
            && contract.resource_lifetime != crate::EffectResourceLifetime::ContinuitySession
            && contract.execution_modes.contains(
                crate::EffectProcessingBackend::Cpu,
                crate::EffectWorkingPrecision::Float32,
            )
            && self.binding.permits_independent_cpu_owners()
    }

    pub fn binding(&self) -> &CustomEffectProcessorBinding {
        &self.binding
    }

    /// Bind held opaque parameters at the exact Sequence time of this invocation.
    pub fn binding_at(
        &self,
        time: TimelineTime,
    ) -> std::borrow::Cow<'_, CustomEffectProcessorBinding> {
        if let Some(sampled) = sample_binary_parameters(self.binding.binary_parameters(), time) {
            std::borrow::Cow::Owned(self.binding.clone().with_binary_parameters(Some(sampled)))
        } else {
            std::borrow::Cow::Borrowed(&self.binding)
        }
    }

    pub fn definition_key(&self) -> &str {
        self.definition.key()
    }

    /// The original frozen author allocation, shared with the visual schedule.
    pub fn author_snapshot(&self) -> &Arc<FlatVideoTransitionDefinitionSnapshot> {
        &self.author
    }

    /// Conservative owner-local cache charge, not allocator/RSS evidence.
    /// Includes the frozen author, schema, captured immutable resources and
    /// generation ownership. Shared payloads remain charged to each cache owner.
    /// Call during preparation, never on the per-frame evaluation path.
    pub fn retained_bytes_estimate(&self) -> usize {
        let author = serde_json::to_vec(&(&self.author.properties, &self.author.params)).map_or(
            usize::MAX,
            |bytes| {
                bytes
                    .len()
                    .saturating_mul(4)
                    .max(std::mem::size_of::<FlatVideoTransitionDefinitionSnapshot>())
            },
        );
        let author_key = match &self.author.definition {
            FlatVideoTransitionDefinition::External { definition_id } => definition_id.capacity(),
            FlatVideoTransitionDefinition::CrossDissolve => 0,
        };
        let runtime = self.binding.runtime_owner.as_ref().map_or(0, |owner| {
            owner
                .effect_key
                .capacity()
                .saturating_add(owner.contract.extension_version.capacity())
        });
        std::mem::size_of::<Self>()
            .saturating_add(author)
            .saturating_add(author_key)
            .saturating_add(self.definition.retained_bytes_estimate())
            .saturating_add(runtime)
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(6))
    }

    fn invalid(&self, reason: impl Into<String>) -> EffectGraphBuildError {
        EffectGraphBuildError::VideoTransitionDefinition {
            definition_key: self.definition.key.clone(),
            transition_id: self.transition_id,
            reason: reason.into(),
        }
    }

    /// Lower frame parameters without changing binding revision or provenance.
    pub fn evaluate(
        &self,
        context: EffectTransitionEvalContext,
    ) -> Result<serde_json::Value, EffectGraphBuildError> {
        self.check_runtime_availability()?;
        let frame = context.effect.frame_context.ok_or_else(|| {
            self.invalid("Transition requires the original Sequence frame context")
        })?;
        if Some(frame.project_geometry()) != self.binding.project_geometry()
            || context.progress.normalized_f64().is_none()
        {
            return Err(self.invalid("Transition owner geometry or exact progress is invalid"));
        }
        for range in context.input_ranges {
            EffectFrameContext::new(frame.frame_rate(), frame.project_geometry(), range)
                .map_err(|error| self.invalid(error.to_string()))?;
        }
        let Some(EffectEvaluatorFactory::Transition(factory)) = &self.definition.evaluator_factory
        else {
            return Err(self.invalid("definition does not have a Transition evaluator"));
        };
        match catch_unwind(AssertUnwindSafe(|| (factory.params)(&self.author, context))) {
            Ok(result) => result.map_err(|reason| self.invalid(reason)),
            Err(_) => {
                self.binding.record_runtime_failure("Transition parameter builder panicked");
                Err(self.invalid("Transition parameter builder panicked"))
            }
        }
    }

    /// Cheap generation/fault-policy admission without parameter callbacks or
    /// native instance creation. Endpoint planners use this before source work.
    pub fn check_runtime_availability(&self) -> Result<(), EffectGraphBuildError> {
        if !crate::extension_contract::effect_extension_is_runtime_available(
            self.definition.key(),
            self.definition.definition_registry_revision(),
            self.definition.extension_contract(),
        ) {
            return Err(self.invalid("registered definition generation is unavailable"));
        }
        Ok(())
    }
}

/// Compile the existing immutable author snapshot through the original registry.
/// Repeated preparation gets a fresh source-provenance token but retains the
/// definition's factory revision, permitting legal instance reuse after edits.
pub fn prepare_video_transition_evaluator(
    transition_id: VideoTransitionId,
    author: Arc<FlatVideoTransitionDefinitionSnapshot>,
    geometry: EffectProjectGeometry,
) -> Result<PreparedVideoTransitionEvaluator, EffectGraphBuildError> {
    let key = match &author.definition {
        FlatVideoTransitionDefinition::External { definition_id } => definition_id.as_str(),
        FlatVideoTransitionDefinition::CrossDissolve => {
            return Err(EffectGraphBuildError::VideoTransitionDefinition {
                definition_key: String::new(),
                transition_id,
                reason: "built-in Transition does not use the external definition registry".into(),
            });
        }
    };
    let invalid = |reason: String| EffectGraphBuildError::VideoTransitionDefinition {
        definition_key: key.to_owned(),
        transition_id,
        reason,
    };
    let definition = effect_definition_by_key(key)
        .ok_or_else(|| invalid("definition is not registered".into()))?;
    if !crate::extension_contract::effect_extension_is_runtime_available(
        definition.key(),
        definition.definition_registry_revision(),
        definition.extension_contract(),
    ) {
        return Err(invalid(
            "registered definition generation is unavailable".into(),
        ));
    }
    let Some(EffectEvaluatorFactory::Transition(factory)) = &definition.evaluator_factory else {
        return Err(invalid(
            "definition is not a named Transition evaluator".into(),
        ));
    };
    definition
        .validate_transition_factory()
        .map_err(|error| invalid(error.to_string()))?;
    let bound_geometry = definition
        .project_geometry_for_instance(&author.params, Some(geometry))
        .map_err(invalid)?;
    let expected = definition
        .resolved_properties(bound_geometry)
        .map_err(|error| invalid(error.to_string()))?;
    crate::prepared::validate_parameter_schemas(&author.properties, &expected).map_err(invalid)?;
    let mut binding = CustomEffectProcessorBinding::bind_named_float_factory_with_revision(
        factory.processor.clone(),
        factory.revision,
        transition_id.into(),
        crate::EffectProcessorInputClock::Sequence,
        Some(geometry),
    )
    .map_err(|error| invalid(error.to_string()))?
    .with_binary_parameters(bind_binary_parameters(&author.properties));
    binding.runtime_owner =
        definition
            .extension_contract()
            .cloned()
            .map(|contract| CustomEffectRuntimeOwner {
                effect_key: definition.key.clone(),
                definition_registry_revision: definition.definition_registry_revision(),
                contract,
            });
    let prepared = PreparedVideoTransitionEvaluator { definition, author, binding, transition_id };
    prepared.check_runtime_availability()?;
    Ok(prepared)
}
