//! Definition-owned factory selection, separate from per-program source proof.
use super::*;

/// Nominal labels in the layout's author clock, never fetch authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectImageInputNominalRange {
    Unbounded,
    Finite(mondrian_core::TimelineTimeRange),
}

/// One named input available for authoring in the registered definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectImageInputDeclaration {
    pub name: String,
    pub optional: bool,
}

/// A selected port's frozen nominal metadata. Source references, availability
/// and retiming remain with the original host producer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectImageInputPort {
    pub name: String,
    pub nominal_range: EffectImageInputNominalRange,
}

/// Lower parameters through this actual instance's selected port metadata.
pub type EffectImageInputRenderParamsBuilder = Arc<
    dyn Fn(
            &EffectNode,
            EffectEvalContext,
            &PreparedEffectImageInputs,
        ) -> Result<Option<serde_json::Value>, EffectGraphBuildError>
        + Send
        + Sync,
>;

/// Prepare immutable implementation metadata for an exact connected-port order.
/// This callback must not create a native instance or resolve Timeline sources.
pub type EffectImageInputFactoryPreparer = Arc<
    dyn Fn(&[String]) -> Result<Arc<dyn crate::EffectFloatProcessorFactory>, EffectGraphBuildError>
        + Send
        + Sync,
>;

pub(super) struct ImageInputFactory {
    declaration: Box<[EffectImageInputDeclaration]>,
    params: EffectImageInputRenderParamsBuilder,
    prepare: EffectImageInputFactoryPreparer,
    pub(super) retained_bytes: usize,
}

/// Immutable factory selection for one real Effect and Definition revision.
/// Reusing this value retains processor identity across parameter preparation;
/// each Prepared Program still receives a distinct named-input provenance token.
/// This value owns neither source references nor a native processing instance.
#[derive(Clone)]
pub struct PreparedEffectImageInputs {
    definition: Arc<ImageInputFactory>,
    definition_revision: u64,
    effect_key: String,
    effect_id: EffectId,
    ports: Arc<[EffectImageInputPort]>,
    clock: crate::EffectProcessorInputClock,
    processor: CustomEffectProcessorBinding,
}

impl std::fmt::Debug for PreparedEffectImageInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedEffectImageInputs")
            .field("effect_id", &self.effect_id)
            .field("ports", &self.ports)
            .field("provider_revision", &self.processor.revision())
            .finish_non_exhaustive()
    }
}

impl PreparedEffectImageInputs {
    pub const fn effect_id(&self) -> EffectId {
        self.effect_id
    }

    /// Exact host slot order, with disconnected optional ports omitted.
    pub fn ports(&self) -> &[EffectImageInputPort] {
        &self.ports
    }

    pub const fn clock(&self) -> crate::EffectProcessorInputClock {
        self.clock
    }

    pub const fn provider_revision(&self) -> u64 {
        self.processor.revision()
    }

    pub(crate) fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.effect_key.capacity())
            .saturating_add(
                self.ports.len().saturating_mul(std::mem::size_of::<EffectImageInputPort>()),
            )
            .saturating_add(
                self.ports
                    .iter()
                    .map(|port| port.name.capacity())
                    .fold(0, usize::saturating_add),
            )
            .saturating_add(self.definition.retained_bytes)
    }

    fn bind_program(&self) -> CustomEffectProcessorBinding {
        let mut processor = self.processor.clone();
        if let crate::EffectFloatProcessorInputRole::NamedImages(slots) = processor.input_role {
            processor.named_inputs = Some(crate::EffectProcessorNamedInputBinding::new(
                self.effect_id.into(),
                slots,
                self.clock,
                processor.alpha_contract.inputs(),
            ));
        }
        processor
    }
}

impl EffectDefinition {
    /// Bind an image producer whose connections are chosen by the host compiler.
    /// The byte estimate covers each immutable factory's captured resources;
    /// port names and native instances are accounted separately.
    pub fn with_image_input_processor_factory(
        mut self,
        declaration: Box<[EffectImageInputDeclaration]>,
        params: EffectImageInputRenderParamsBuilder,
        prepare: EffectImageInputFactoryPreparer,
        retained_factory_bytes: usize,
    ) -> Self {
        let declaration_bytes = std::mem::size_of_val(declaration.as_ref()).saturating_add(
            declaration
                .iter()
                .map(|port| port.name.capacity())
                .fold(0, usize::saturating_add),
        );
        self.evaluator_factory = Some(EffectEvaluatorFactory::ImageInputs(Arc::new(
            ImageInputFactory {
                declaration,
                params,
                prepare,
                retained_bytes: retained_factory_bytes.saturating_add(declaration_bytes),
            },
        )));
        self.execution_contract.topology = EffectGraphTopology::GeneralDag;
        self
    }

    /// Project the same registered factory's authoring declaration to UI callers.
    pub fn image_input_declaration(&self) -> &[EffectImageInputDeclaration] {
        match &self.evaluator_factory {
            Some(EffectEvaluatorFactory::ImageInputs(factory)) => &factory.declaration,
            _ => &[],
        }
    }

    /// Select a factory without loading a native instance. A previous selection
    /// is reusable only for this exact Definition, occurrence, clock and port
    /// order. The host separately owns equality of the actual source recipes.
    pub fn prepare_image_inputs(
        &self,
        effect: &EffectNode,
        ports: &[EffectImageInputPort],
        clock: crate::EffectProcessorInputClock,
        previous: Option<&PreparedEffectImageInputs>,
    ) -> Result<PreparedEffectImageInputs, EffectGraphBuildError> {
        let invalid = |reason: &str| EffectGraphBuildError::InvalidAuthorState {
            effect_key: self.key.clone(),
            effect_id: effect.id,
            reason: reason.into(),
        };
        let Some(EffectEvaluatorFactory::ImageInputs(factory)) = &self.evaluator_factory else {
            return Err(invalid(
                "definition does not declare compiler-selected image inputs",
            ));
        };
        if effect.effect_type.key() != self.key || self.definition_registry_revision == 0 {
            return Err(invalid(
                "image inputs require the actual registered Effect definition",
            ));
        }
        if !crate::extension_contract::effect_extension_is_runtime_available(
            self.key(),
            self.definition_registry_revision,
            self.extension_contract(),
        ) {
            return Err(EffectGraphBuildError::RuntimeUnavailable {
                effect_key: self.key.clone(),
                effect_id: effect.id,
            });
        }
        let mut seen = std::collections::HashSet::new();
        if ports.len() > u16::MAX as usize
            || ports.iter().any(|port| {
                port.name.is_empty()
                    || !seen.insert(port.name.as_str())
                    || match port.nominal_range {
                        EffectImageInputNominalRange::Unbounded => false,
                        EffectImageInputNominalRange::Finite(range) => {
                            range.duration.is_negative() || range.is_empty() || range.end().is_err()
                        }
                    }
            })
        {
            return Err(invalid(
                "image input ports need bounded distinct names and valid nominal ranges",
            ));
        }
        if let Some(previous) = previous.filter(|previous| {
            Arc::ptr_eq(factory, &previous.definition)
                && previous.definition_revision == self.definition_registry_revision
                && previous.effect_id == effect.id
                && previous.clock == clock
                && previous.ports.len() == ports.len()
                && previous.ports.iter().zip(ports).all(|(a, b)| a.name == b.name)
        }) {
            let mut selection = previous.clone();
            if selection.ports.as_ref() != ports {
                selection.ports = ports.into();
            }
            return Ok(selection);
        }
        let names = ports.iter().map(|port| port.name.clone()).collect::<Vec<_>>();
        let processor = match catch_unwind(AssertUnwindSafe(|| (factory.prepare)(&names))) {
            Ok(result) => result?,
            Err(_) => {
                record_extension_runtime_failure(
                    self.key(),
                    self.definition_registry_revision,
                    self.extension_contract(),
                    "effect image input preparer panicked",
                );
                return Err(EffectGraphBuildError::BuilderPanicked {
                    effect_key: self.key.clone(),
                    effect_id: effect.id,
                });
            }
        };
        let role = processor.input_role();
        let alpha = processor.alpha_contract();
        let valid = processor.occurrence_kind() == crate::EffectProcessorOccurrenceKind::Effect
            && match role {
                crate::EffectFloatProcessorInputRole::NoImage => {
                    ports.is_empty()
                        && !processor.requires_input_service()
                        && alpha.is_valid_source()
                }
                crate::EffectFloatProcessorInputRole::NamedImages(slots) => {
                    usize::from(slots.get()) == ports.len()
                        && processor.requires_input_service()
                        && alpha.is_valid_named()
                }
                crate::EffectFloatProcessorInputRole::SingleImage => false,
            };
        if !valid {
            return Err(invalid(
                "image input factory differs from the selected layout or owner",
            ));
        }
        let supports_image_output = processor.supports_image_output();
        if self.execution_contract.state_model == crate::EffectStateModel::StatefulSequential
            && !supports_image_output
        {
            return Err(invalid(
                "an ordered image input factory must produce complete images",
            ));
        }
        Ok(PreparedEffectImageInputs {
            definition: factory.clone(),
            definition_revision: self.definition_registry_revision,
            effect_key: self.key.clone(),
            effect_id: effect.id,
            ports: ports.into(),
            clock,
            processor: CustomEffectProcessorBinding {
                revision: NEXT_CUSTOM_PROCESSOR_REVISION.fetch_add(1, Ordering::AcqRel),
                alpha_contract: alpha,
                input_role: role,
                image_scale_requirement: processor.image_scale_requirement(),
                requires_input_service: processor.requires_input_service(),
                supports_image_layout: processor.supports_image_layout(),
                supports_image_output,
                supports_interactive_preview: processor.supports_interactive_preview(),
                permits_independent_cpu_owners: processor.permits_independent_cpu_owners(),
                processor: CustomEffectProcessor::Float32Factory(processor),
                runtime_owner: None,
                occurrence_id: Some(effect.id.into()),
                named_inputs: None,
                project_geometry: None,
                binary_parameters: None,
            },
        })
    }
}

pub(super) fn prepare_evaluator(
    definition: &EffectDefinition,
    factory: &Arc<ImageInputFactory>,
    effect: &EffectNode,
    resources: EffectPreparationContext<'_>,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let input = resources.image_inputs.iter().find(|input| input.effect_id == effect.id);
    let input = input
        .filter(|input| {
            Arc::ptr_eq(factory, &input.definition)
                && input.definition_revision == definition.definition_registry_revision
                && input.effect_key == definition.key
        })
        .ok_or_else(|| EffectGraphBuildError::InvalidAuthorState {
            effect_key: definition.key.clone(),
            effect_id: effect.id,
            reason: "effect has no matching compiler-selected image input layout".into(),
        })?;
    let processor = input.bind_program();
    let named_image_inputs = processor.named_inputs.as_ref().map(|input| Arc::new(input.clone()));
    let key = definition.key.clone();
    let params = factory.params.clone();
    let metadata = input.clone();
    let owned_key_bytes = key.capacity().saturating_add(metadata.effect_key.capacity());
    let mut evaluator = PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
        if let Some(params) = params(effect, context, &metadata)? {
            graph.append_custom_source(EffectRenderOp::Custom {
                key: key.clone(),
                params,
                cache_key: None,
                cache_policy: EffectCachePolicy::Uncacheable,
                processor: Some(processor.clone()),
            });
        }
        Ok(())
    }));
    evaluator = evaluator.with_retained_resource_bytes(owned_key_bytes);
    evaluator.named_image_inputs = named_image_inputs;
    Ok(evaluator)
}
