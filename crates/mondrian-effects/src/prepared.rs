use crate::{
    effect::{
        bind_binary_parameters, effect_definition, effect_registry_revision,
        sample_binary_parameters, EffectBinaryParameters, EffectDefinition, EffectEvalContext,
        EffectFrameContext, EffectGraphBuildError, EffectPreparationContext,
        EffectResourceDependency, PreparedEffectEvaluator, PreparedEffectImageInputs,
        PreparedLut3D,
    },
    graph::{
        identity_compiled_effect_graph, prepare_effect_graph_topology, CompiledEffectGraph,
        CompiledEffectStageBinding, EffectGraphBuilderState, EffectGraphNode, EffectGraphNodeId,
        EffectGraphNodeKind, EffectRenderGraph, EffectStageOrigin, PreparedEffectGraphTopology,
    },
    mask::MaskComponent,
    EffectDeterminism, EffectExecutionContract, EffectExecutionEnvelope, EffectExecutionModes,
    EffectExecutionSession, EffectGraphTopology, EffectResourceLifetime, EffectRoiPropagation,
    EffectStateModel, EffectTemporalInputExtent, LutPreparationCache,
};
use mondrian_core::{
    automation::PropertyValue, effect_data::EffectNode, EffectId, GradeGraph, GradeGraphNodeId,
    GradeGraphNodeKind, TimelineTime, WorkingColorSpace,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::Arc,
};

const MAX_DEFINITION_BIND_RETRIES: usize = 32;

#[derive(Clone, Default)]
struct AuxiliaryEvaluation {
    preview: bool,
    unavailable: Arc<[mondrian_core::VisualSourceReference]>,
}

/// Canonical instant used for the prepared zero-time proof.
///
/// A frame-context effect may require its authored time to lie inside the
/// clip's half-open owner range. The first valid instant is then the owner
/// start rather than `TimelineTime::ZERO`; frame-less programs keep zero.
fn zero_evaluation_time(frame_context: Option<EffectFrameContext>) -> TimelineTime {
    frame_context.map_or(TimelineTime::ZERO, |context| {
        context.available_range().start
    })
}

#[cfg(test)]
#[path = "prepared_input_tests.rs"]
mod input_tests;

#[cfg(test)]
#[path = "prepared_fill_tests.rs"]
mod fill_tests;

#[cfg(test)]
#[path = "prepared_mask_path_stroke_tests.rs"]
mod mask_path_stroke_tests;

#[cfg(test)]
#[path = "prepared_auxiliary_tests.rs"]
mod auxiliary_tests;

#[cfg(test)]
#[path = "prepared_auxiliary_preview_tests.rs"]
mod auxiliary_preview_tests;

#[derive(Clone)]
struct PreparedEffectInstance {
    effect: EffectNode,
    definition: Arc<EffectDefinition>,
    evaluator: PreparedEffectEvaluator,
    binary_parameters: Option<Arc<EffectBinaryParameters>>,
}

/// Definition-bound, resource-prepared visual effect stack.
#[derive(Clone)]
pub struct PreparedEffectStack {
    instances: Arc<[PreparedEffectInstance]>,
    image_inputs: Option<Arc<[PreparedEffectImageInputs]>>,
    working_color_space: WorkingColorSpace,
    frame_context: Option<EffectFrameContext>,
    masks: Arc<[MaskComponent]>,
    execution_envelope: EffectExecutionEnvelope,
    dependencies: Arc<[EffectResourceDependency]>,
    definition_registry_revision: u64,
    zero_graph: Arc<EffectRenderGraph>,
    zero_stage_bindings: Arc<[CompiledEffectStageBinding]>,
    auxiliary_preview: bool,
}

#[derive(Debug, Clone)]
struct EvaluatedEffectGraph {
    graph: EffectRenderGraph,
    stage_bindings: Arc<[CompiledEffectStageBinding]>,
}

impl std::fmt::Debug for PreparedEffectStack {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedEffectStack")
            .field("instance_count", &self.instances.len())
            .field("working_color_space", &self.working_color_space)
            .field("frame_context", &self.frame_context)
            .field("execution_envelope", &self.execution_envelope)
            .field("dependencies", &self.dependencies)
            .field(
                "definition_registry_revision",
                &self.definition_registry_revision,
            )
            .finish_non_exhaustive()
    }
}

impl PreparedEffectStack {
    fn image_inputs(&self) -> &[PreparedEffectImageInputs] {
        self.image_inputs.as_deref().unwrap_or(&[])
    }

    /// Bind definitions, validate exact parameter schemas, resolve immutable
    /// resources, and validate the initial graph topology.
    pub fn prepare(
        effects: &[EffectNode],
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, EffectGraphBuildError> {
        let lut_cache = LutPreparationCache::uncached();
        Self::prepare_with_lut_cache(effects, working_color_space, &lut_cache)
    }

    /// Bind definitions and immutable resources through one caller-owned LUT
    /// preparation cache.
    pub fn prepare_with_lut_cache(
        effects: &[EffectNode],
        working_color_space: WorkingColorSpace,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_with_optional_frame_context(
            effects,
            working_color_space,
            None,
            EffectPreparationContext::new(lut_cache),
            &[],
            false,
        )
    }

    /// Prepare a stack whose effects may explicitly sample authored clip masks.
    /// This does not apply the clip's final mask mix to the stack output.
    pub fn prepare_with_masks(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_with_optional_frame_context(
            effects,
            working_color_space,
            None,
            EffectPreparationContext::new(&LutPreparationCache::uncached()),
            masks,
            false,
        )
    }

    fn prepare_with_optional_frame_context(
        effects: &[EffectNode],
        working_color_space: WorkingColorSpace,
        frame_context: Option<EffectFrameContext>,
        resources: EffectPreparationContext<'_>,
        masks: &[MaskComponent],
        auxiliary_preview: bool,
    ) -> Result<Self, EffectGraphBuildError> {
        let mut concurrent_change = None;
        for _ in 0..MAX_DEFINITION_BIND_RETRIES {
            match Self::prepare_once(
                effects,
                working_color_space,
                frame_context,
                resources,
                masks,
                auxiliary_preview,
            ) {
                Err(error @ EffectGraphBuildError::DefinitionRegistryChanged { .. }) => {
                    concurrent_change = Some(error);
                }
                result => return result,
            }
        }
        match concurrent_change {
            Some(error) => Err(error),
            None => Err(EffectGraphBuildError::InvalidGraph),
        }
    }

    fn prepare_once(
        effects: &[EffectNode],
        working_color_space: WorkingColorSpace,
        frame_context: Option<EffectFrameContext>,
        resources: EffectPreparationContext<'_>,
        masks: &[MaskComponent],
        auxiliary_preview: bool,
    ) -> Result<Self, EffectGraphBuildError> {
        let mut input_owners = HashSet::new();
        for input in resources.image_inputs() {
            if !input_owners.insert(input.effect_id())
                || effects.iter().filter(|effect| effect.id == input.effect_id()).count() != 1
            {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key: "image_inputs".into(),
                    effect_id: input.effect_id(),
                    reason: "input layout must identify one distinct author Effect in this stack"
                        .into(),
                });
            }
        }
        let definition_registry_revision = effect_registry_revision();
        let mut instances = Vec::new();
        let mut dependencies = Vec::new();
        let mut execution_contract = EffectExecutionContract::IDENTITY;
        let mut stage_contracts = Vec::new();

        for effect in effects.iter().filter(|effect| effect.is_enabled) {
            let effect_key = effect.effect_type.key();
            let definition = effect_definition(&effect.effect_type).ok_or_else(|| {
                EffectGraphBuildError::DefinitionUnavailable {
                    effect_key: effect_key.clone(),
                    effect_id: effect.id,
                }
            })?;
            if !crate::extension_contract::effect_extension_is_runtime_available(
                definition.key(),
                definition.definition_registry_revision(),
                definition.extension_contract(),
            ) {
                return Err(EffectGraphBuildError::RuntimeUnavailable {
                    effect_key,
                    effect_id: effect.id,
                });
            }
            if !definition.has_evaluator() {
                return Err(EffectGraphBuildError::EvaluationUnsupported {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                });
            }

            validate_effect_schema_in_project(
                effect,
                &definition,
                frame_context.map(|context| context.project_geometry()),
            )?;
            let definition = specialize_builtin_definition(effect, definition, frame_context);
            let contract = definition.execution_contract();
            contract.validate().map_err(|error| {
                EffectGraphBuildError::InvalidExecutionContract {
                    reason: format!("{}: {error}", definition.key()),
                }
            })?;
            if contract.execution_modes.is_empty() {
                return Err(EffectGraphBuildError::ExecutionContractUnavailable {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                });
            }
            // In preview a clip remains visible while its analysis is pending.
            // Keep malformed evidence and all strict preparation failures observable.
            let evaluator =
                match definition.prepare_evaluator(effect, working_color_space, resources) {
                    Err(EffectGraphBuildError::ResourceUnavailable { .. })
                        if auxiliary_preview
                            && matches!(
                                effect.effect_type,
                                crate::EffectType::Stabilizer
                                    | crate::EffectType::PointTracker
                                    | crate::EffectType::AutoReframe
                                    | crate::EffectType::RollingShutterRepair
                                    | crate::EffectType::SphericalStabilizer
                                    | crate::EffectType::CameraTracker
                            ) =>
                    {
                        continue
                    }
                    other => other?,
                };
            execution_contract = execution_contract.compose(contract).map_err(|error| {
                EffectGraphBuildError::InvalidExecutionContract { reason: error.to_string() }
            })?;
            stage_contracts.push(contract);
            if !evaluator.dependencies().is_empty()
                && contract.resource_lifetime < EffectResourceLifetime::PreparedProgram
            {
                return Err(EffectGraphBuildError::ExecutionContractViolation {
                    effect_key: effect.effect_type.key(),
                    effect_id: effect.id,
                    violation: Box::new(
                        crate::EffectExecutionContractViolation::ResourceLifetimeTooShort {
                            declared: contract.resource_lifetime,
                            required: EffectResourceLifetime::PreparedProgram,
                        },
                    ),
                });
            }
            dependencies.extend_from_slice(evaluator.dependencies());
            instances.push(PreparedEffectInstance {
                effect: effect.clone(),
                binary_parameters: bind_binary_parameters(&effect.properties),
                definition,
                evaluator,
            });
        }
        let instances: Arc<[PreparedEffectInstance]> = instances.into();
        // Ordinary stacks retain no duplicate mask payload; only effects that
        // explicitly sample masks need their original, unfiltered author list.
        let masks = if !masks.is_empty()
            && instances.iter().any(|instance| {
                fill_may_use_masks(&instance.effect)
                    || object_removal_may_use_masks(&instance.effect)
                    || mask_path_stroke_may_use_all_masks(&instance.effect)
                    || contour_lights_may_use_masks(&instance.effect)
                    || instance.effect.properties.iter().any(|(_, property)| {
                        matches!(
                            property.static_value(),
                            PropertyValue::MaskReference(Some(_))
                        )
                    })
            }) {
            masks
        } else {
            &[]
        };
        let masks: Arc<[MaskComponent]> = masks.into();
        let zero_evaluation = evaluate_instances(
            &instances,
            working_color_space,
            frame_context,
            zero_evaluation_time(frame_context),
            &masks,
            &AuxiliaryEvaluation { preview: auxiliary_preview, ..Default::default() },
        )?;
        // Preparation proves both acyclicity and the declared topology at one
        // canonical instant. Every later evaluation repeats the per-instance
        // topology check before a new shape can enter its execution Session.
        prepare_effect_graph_topology(&zero_evaluation.graph)
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        let final_registry_revision = effect_registry_revision();
        if final_registry_revision != definition_registry_revision {
            return Err(EffectGraphBuildError::DefinitionRegistryChanged {
                before: definition_registry_revision,
                after: final_registry_revision,
            });
        }

        Ok(Self {
            instances,
            image_inputs: {
                let inputs = effects
                    .iter()
                    .filter(|effect| effect.is_enabled)
                    .filter_map(|effect| {
                        resources
                            .image_inputs()
                            .iter()
                            .find(|input| input.effect_id() == effect.id)
                            .cloned()
                    })
                    .collect::<Vec<_>>();
                if inputs.is_empty() {
                    None
                } else {
                    Some(inputs.into())
                }
            },
            working_color_space,
            frame_context,
            masks,
            execution_envelope: EffectExecutionEnvelope::new(
                execution_contract,
                Arc::<[EffectExecutionContract]>::from(stage_contracts),
            ),
            dependencies: dependencies.into(),
            definition_registry_revision,
            zero_graph: Arc::new(zero_evaluation.graph),
            zero_stage_bindings: zero_evaluation.stage_bindings,
            auxiliary_preview,
        })
    }

    /// Evaluate only frame-varying parameters into a graph instance.
    pub fn evaluate_graph(
        &self,
        time: TimelineTime,
    ) -> Result<EffectRenderGraph, EffectGraphBuildError> {
        if time == zero_evaluation_time(self.frame_context) {
            return Ok((*self.zero_graph).clone());
        }
        Ok(evaluate_instances(
            &self.instances,
            self.working_color_space,
            self.frame_context,
            time,
            &self.masks,
            &AuxiliaryEvaluation {
                preview: self.auxiliary_preview,
                ..Default::default()
            },
        )?
        .graph)
    }

    fn evaluate_with_stage_bindings_and_sources(
        &self,
        time: TimelineTime,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
        if time == zero_evaluation_time(self.frame_context) && unavailable.is_empty() {
            return Ok(EvaluatedEffectGraph {
                graph: (*self.zero_graph).clone(),
                stage_bindings: Arc::clone(&self.zero_stage_bindings),
            });
        }
        evaluate_instances(
            &self.instances,
            self.working_color_space,
            self.frame_context,
            time,
            &self.masks,
            &AuxiliaryEvaluation {
                preview: self.auxiliary_preview,
                unavailable: unavailable.into(),
            },
        )
    }

    /// Aggregated execution contract for the complete stack.
    pub const fn execution_contract(&self) -> EffectExecutionContract {
        self.execution_envelope.aggregate()
    }

    /// Ordered per-stage contracts and homogeneous-backend evidence.
    pub fn execution_envelope(&self) -> &EffectExecutionEnvelope {
        &self.execution_envelope
    }

    /// Definition registry revision bound during preparation.
    pub const fn definition_registry_revision(&self) -> u64 {
        self.definition_registry_revision
    }

    /// Immutable resources retained by the stack.
    pub fn dependencies(&self) -> &[EffectResourceDependency] {
        &self.dependencies
    }

    /// Whether this stack retains any resource whose currentness is external
    /// to the owning Sequence revision.
    pub fn has_external_dependencies(&self) -> bool {
        !self.dependencies.is_empty()
    }

    fn retained_bytes_estimate(&self) -> usize {
        let instances = self
            .instances
            .iter()
            .map(|instance| {
                let mut author = mondrian_core::AuthoringFootprintCollector::new();
                let author_bytes = author.collect(&instance.effect).map_or(usize::MAX, |()| {
                    usize::try_from(author.finish().total_bytes()).unwrap_or(usize::MAX)
                });
                std::mem::size_of::<PreparedEffectInstance>()
                    .saturating_add(author_bytes)
                    .saturating_add(instance.definition.retained_bytes_estimate())
                    .saturating_add(instance.evaluator.retained_bytes_estimate())
            })
            .fold(0_usize, usize::saturating_add);
        let dependencies = self
            .dependencies
            .iter()
            .map(crate::effect::effect_resource_dependency_retained_bytes)
            .fold(0_usize, usize::saturating_add);
        let binding_nodes = self
            .zero_stage_bindings
            .iter()
            .map(CompiledEffectStageBinding::heap_bytes_estimate)
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(self.masks.iter().fold(0usize, |bytes, mask| {
                bytes
                    .saturating_add(std::mem::size_of::<MaskComponent>())
                    .saturating_add(serde_json::to_vec(mask).map_or(1024, |value| value.len()))
            }))
            .saturating_add(
                self.instances
                    .len()
                    .saturating_mul(std::mem::size_of::<PreparedEffectInstance>()),
            )
            .saturating_add(instances)
            .saturating_add(
                self.image_inputs()
                    .iter()
                    .map(PreparedEffectImageInputs::retained_bytes_estimate)
                    .fold(0, usize::saturating_add),
            )
            .saturating_add(
                self.execution_envelope
                    .stages()
                    .len()
                    .saturating_mul(std::mem::size_of::<EffectExecutionContract>()),
            )
            .saturating_add(
                self.dependencies
                    .len()
                    .saturating_mul(std::mem::size_of::<EffectResourceDependency>()),
            )
            .saturating_add(dependencies)
            .saturating_add(self.zero_graph.retained_bytes_estimate())
            .saturating_add(
                self.zero_stage_bindings
                    .len()
                    .saturating_mul(std::mem::size_of::<CompiledEffectStageBinding>()),
            )
            .saturating_add(binding_nodes)
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(8))
    }
}

pub(crate) fn validate_effect_schema_in_project(
    effect: &EffectNode,
    definition: &EffectDefinition,
    project_geometry: Option<crate::EffectProjectGeometry>,
) -> Result<(), EffectGraphBuildError> {
    effect.validate_author_state().map_err(|error| {
        let reason = if effect.effect_type == crate::EffectType::GaussianBlur {
            crate::gaussian_blur::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::Crop {
            crate::crop::authored_validation_reason(effect).unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::Vignette {
            crate::vignette::authored_validation_reason(effect).unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::ChromaticAberration {
            crate::prism_blur::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::GamutCompression {
            crate::gamut_limiter::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::Grain {
            crate::film_grain::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::HighlightRecovery {
            crate::shadow_highlight::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::ColorCompressor {
            crate::color_compressor::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::GamutMapping {
            crate::gamut_mapping_effect::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else if effect.effect_type == crate::EffectType::IntegratedColor {
            crate::integrated_color::authored_validation_reason(effect)
                .unwrap_or_else(|| error.to_string())
        } else {
            error.to_string()
        };
        EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        }
    })?;

    let geometry = definition
        .project_geometry_for_instance(&effect.params, project_geometry)
        .map_err(|reason| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        })?;
    let resolved = definition.resolved_properties(geometry).map_err(|error| {
        EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: error.to_string(),
        }
    })?;
    let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason,
    };
    validate_parameter_layout(&effect.properties, &resolved).map_err(invalid)?;
    validate_control_values(effect).map_err(invalid)
}

/// Typed readers validate cross-control invariants after the definition has
/// established identity, shape and animation constraints. Frame-dependent
/// values are also checked by the graph builder at their actual sample time.
fn validate_control_values(effect: &EffectNode) -> Result<(), String> {
    use crate::EffectType;
    let time = TimelineTime::ZERO;
    let space = WorkingColorSpace::LinearRec709;
    match effect.effect_type {
        EffectType::BasicCorrection => {
            crate::exposure_grade_from_node(effect, time).map_err(|error| error.to_string())?;
        }
        EffectType::WhiteBalance => {
            crate::effect::white_balance_parameters(effect, space, time)?;
        }
        EffectType::ColorWheel => {
            crate::three_way_color::three_way_color_parameters(effect, time, space)
                .map_err(|error| error.to_string())?;
        }
        EffectType::Qualifier => {
            crate::qualifier_keyer::qualifier_keyer_parameters(effect, time, space)
                .map_err(|error| error.to_string())?;
        }
        EffectType::LumaKey => {
            crate::effect::luma_key_parameters(effect, time)?;
        }
        EffectType::ChromaKey => {
            crate::effect::chroma_key_parameters(effect, time)?;
        }
        EffectType::CircleEllipse => {
            let context = crate::EffectEvalContext {
                time,
                working_color_space: space,
                frame_context: None,
            };
            crate::effect::circle_ellipse_parameters(effect, &context)?;
        }
        EffectType::ChromaticAberration => {
            crate::prism_blur::prism_blur_grade_from_node(effect, time)
                .map_err(|error| error.to_string())?;
        }
        EffectType::Grain => {
            crate::film_grain::evaluate_film_grain(effect, time, None)
                .map_err(|error| error.to_string())?;
        }
        EffectType::HighlightRecovery => {
            crate::shadow_highlight::shadow_highlight_grade_from_node(effect, time, space)
                .map_err(|error| error.to_string())?;
        }
        EffectType::IntegratedColor => {
            crate::integrated_color::integrated_color_grade_from_node(effect, time, space)
                .map_err(|error| error.to_string())?;
        }
        _ => {}
    }
    Ok(())
}

type BoundSchemas<'a> =
    HashMap<&'a mondrian_core::ParameterId, &'a mondrian_core::automation::ParameterSchema>;

fn bound_schemas(
    properties: &mondrian_core::automation::PropertyBag,
) -> Result<BoundSchemas<'_>, String> {
    let mut schemas = HashMap::new();
    for (_, property) in properties.iter() {
        let id = property.descriptor.parameter_id();
        if schemas.insert(id, &property.descriptor.schema).is_some() {
            return Err(format!(
                "author bag contains duplicate parameter identities for {id}"
            ));
        }
    }
    Ok(schemas)
}

/// Match definition IDs, independent of placement paths and property order.
/// The success path borrows keys and schemas. Collect sorted diagnostics only
/// when a malformed snapshot needs a complete account of its differences.
pub(crate) fn validate_parameter_layout(
    properties: &mondrian_core::automation::PropertyBag,
    resolved: &mondrian_core::automation::PropertyBag,
) -> Result<(), String> {
    let actual = bound_schemas(properties)?;
    let expected = bound_schemas(resolved)?;
    if actual == expected {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut changed = Vec::new();
    for (id, schema) in &expected {
        match actual.get(id) {
            None => missing.push(id.as_str()),
            Some(other) if other != schema => changed.push(id.as_str()),
            Some(_) => {}
        }
    }
    if missing.is_empty() && expected.len() == actual.len() {
        changed.sort_unstable();
        return Err(format!(
            "parameter schema `{}` differs from the bound definition",
            changed[0]
        ));
    }
    let mut unexpected = Vec::new();
    let mut present = Vec::new();
    for id in actual.keys() {
        if expected.contains_key(id) {
            present.push(id.as_str());
        } else {
            unexpected.push(id.as_str());
        }
    }
    missing.sort_unstable();
    unexpected.sort_unstable();
    present.sort_unstable();
    Err(format!(
        "definition declares {} parameters but the instance carries {}; missing: {missing:?}; unexpected: {unexpected:?}; present: {present:?}",
        expected.len(), actual.len()
    ))
}

pub(crate) fn validate_parameter_schemas(
    properties: &mondrian_core::automation::PropertyBag,
    resolved: &mondrian_core::automation::PropertyBag,
) -> Result<(), String> {
    properties.validate().map_err(|error| error.to_string())?;
    validate_parameter_layout(properties, resolved)
}

fn mask_path_stroke_may_use_all_masks(effect: &EffectNode) -> bool {
    if !matches!(
        effect.effect_type,
        crate::EffectType::MaskPathStroke | crate::EffectType::Scribble
    ) {
        return false;
    }
    let all_masks = effect.effect_type.parameter_id("all_masks").expect("builtin All Masks");
    // A later Hold key can enable All Masks even if its zero-time and static values are false.
    effect.properties.iter().any(|(_, property)| {
        property.descriptor.parameter_id() == &all_masks
            && (matches!(property.static_value(), PropertyValue::Bool(true))
                || (property.is_enabled() && property.is_animated()))
    })
}

/// A dynamic selector needs mask geometry retained, but does not prove
/// that all evaluations can bypass image analysis.
fn contour_lights_stroke_selection(
    effect: &EffectNode,
) -> Option<crate::ContourLightsStrokeSource> {
    let stroke = effect.effect_type.parameter_id("stroke").ok()?;
    let (_, property) =
        effect.properties.iter().find(|(_, p)| p.descriptor.parameter_id() == &stroke)?;
    if property.is_animated() {
        return None;
    }
    match property.static_value() {
        PropertyValue::Enum(value) => crate::ContourLightsStrokeSource::from_key(value),
        _ => None,
    }
}

fn contour_lights_may_use_masks(effect: &EffectNode) -> bool {
    effect.effect_type == crate::EffectType::ContourLights
        && contour_lights_stroke_selection(effect)
            != Some(crate::ContourLightsStrokeSource::ImageContours)
}

fn fill_may_use_masks(effect: &EffectNode) -> bool {
    if effect.effect_type != crate::EffectType::Fill {
        return false;
    }
    let parameters = [
        effect
            .effect_type
            .parameter_id("fill_mask")
            .expect("builtin Fill mask parameter"),
        effect
            .effect_type
            .parameter_id("all_masks")
            .expect("builtin Fill all masks parameter"),
    ];
    effect.properties.iter().any(|(_, property)| {
        let id = property.descriptor.parameter_id();
        let Some(index) = parameters.iter().position(|candidate| candidate == id) else {
            return false;
        };
        (property.is_enabled() && property.is_animated())
            || match property.static_value() {
                mondrian_core::automation::PropertyValue::Float(value) => {
                    if index == 0 {
                        *value != 0.0
                    } else {
                        *value >= 0.5
                    }
                }
                _ => true,
            }
    })
}

/// Object Removal consumes every enabled clip-local mask as its removal matte.
///
/// Unlike the parameter-selecting effects, there is no static switch that can
/// prove masks unused: even a mask authored after preparation may matter on a
/// later frame.
fn object_removal_may_use_masks(effect: &EffectNode) -> bool {
    effect.effect_type == crate::EffectType::ObjectRemoval
}

fn specialize_builtin_definition(
    effect: &EffectNode,
    definition: Arc<EffectDefinition>,
    frame_context: Option<EffectFrameContext>,
) -> Arc<EffectDefinition> {
    // A plugin's published envelope is a claim to validate. Inferring it
    // from that same plugin's ports would mask an optimistic declaration.
    if matches!(effect.effect_type, crate::EffectType::External(_)) {
        return definition;
    }
    let contract = definition.execution_contract();
    let specialized = match effect.effect_type {
        crate::EffectType::ContourLights
            if contour_lights_stroke_selection(effect) == Some(crate::ContourLightsStrokeSource::MaskPaths) =>
        {
            EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                ..contract
            }
        }
        crate::EffectType::Echo => EffectExecutionContract {
            temporal_input: echo_author_time_extent(effect),
            ..contract
        },
        crate::EffectType::PosterizeTime => EffectExecutionContract {
            temporal_input: posterize_time_author_time_extent(effect),
            ..contract
        },
        crate::EffectType::MotionDeblur => EffectExecutionContract {
            temporal_input: crate::motion_deblur::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::MotionBlur => EffectExecutionContract {
            temporal_input: crate::motion_blur::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::TimeDisplacement => EffectExecutionContract {
            temporal_input: time_displacement_author_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::Timewarp => EffectExecutionContract {
            roi_propagation: if crate::effect::timewarp::requires_full_frame(effect) {
                crate::EffectRoiPropagation::FullFrame
            } else {
                contract.roi_propagation
            },
            temporal_input: frame_context.map_or(EffectTemporalInputExtent::UNBOUNDED, |frame| {
                let span = crate::EffectTemporalSpan::Finite(frame.available_range().duration);
                EffectTemporalInputExtent { past: span, future: span }
            }),
            ..contract
        },
        crate::EffectType::Denoise => EffectExecutionContract {
            temporal_input: crate::effect::denoise::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::Deflicker => EffectExecutionContract {
            // The static Definition keeps an unbounded floor, while each
            // authored instance declares the owner's exact past-only span that
            // covers its first-frame reference. Without a frame grid there is
            // no finite span and the builder already fails closed.
            temporal_input: frame_context.map_or(EffectTemporalInputExtent::UNBOUNDED, |frame| {
                EffectTemporalInputExtent {
                    past: crate::EffectTemporalSpan::Finite(frame.available_range().duration),
                    future: crate::EffectTemporalSpan::None,
                }
            }),
            ..contract
        },
        crate::EffectType::SimpleWireRemoval => EffectExecutionContract {
            // Spatial styles, static rounded-zero Frame Offset and statically
            // identity geometry stay on the current frame. A temporal Frame
            // Offset declares a finite symmetric envelope of at most 121 frames
            // (or the owner duration); without a frame grid the builder already
            // fails closed and the contract keeps the unbounded floor.
            temporal_input: crate::simple_wire_removal::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::AutoCorrect => EffectExecutionContract {
            // Static zero-smoothing grades (including inert scene-only state)
            // and a statically 100% blend keep the current frame. A
            // temporal-capable instance declares a finite symmetric envelope of
            // the whole owner duration; without a frame grid the builder fails
            // closed and the contract keeps the unbounded floor.
            temporal_input: crate::auto_correct::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::HighlightRecovery => EffectExecutionContract {
            // Auto mode can require a symmetric span of the owner duration.
            temporal_input: crate::shadow_highlight::author_time_extent(effect, frame_context),
            ..contract
        },
        crate::EffectType::Grain => EffectExecutionContract {
            // Matte and comparison branches can be animated. Only the
            // retimed matte can require a frame outside the current time.
            topology: EffectGraphTopology::GeneralDag,
            temporal_input: crate::film_grain::author_time_extent(effect),
            ..contract
        },
        crate::EffectType::Fill if fill_may_use_masks(effect) => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            topology: EffectGraphTopology::GeneralDag,
            ..contract
        },
        crate::EffectType::ObjectRemoval => EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            topology: EffectGraphTopology::GeneralDag,
            ..contract
        },
        crate::EffectType::DepthBlur if crate::effect::uses_source_z(effect) => contract,
        crate::EffectType::ParticleSystem if !effect.properties.iter().any(|(_,p)| {
            matches!(p.static_value(),PropertyValue::VisualSource(value) if *value != mondrian_core::VisualSourceReference::Unbound)
        }) => EffectExecutionContract {
            // Procedural particles need only the primary tile and a linear stack.
            topology: EffectGraphTopology::LinearChain,
            roi_propagation:EffectRoiPropagation::PixelLocal,
            ..contract
        },
        crate::EffectType::Stabilizer => {
            let limit=crate::effect::stabilizer::history_limit(effect);
            if limit.is_zero() && crate::effect::stabilizer::local_strength(effect)==0. {
                return definition;
            }
            EffectExecutionContract {
                topology: EffectGraphTopology::GeneralDag,
                temporal_input: crate::graph::temporal_input_extent_for_sample_offset(limit),
                ..contract
            }
        },
        crate::EffectType::VideoCollage => {
            let Ok(sources) = crate::video_collage::video_collage_sources(effect) else {
                return definition;
            };
            let temporal_input = sources
                .tiles
                .iter()
                .filter_map(|tile| {
                    if tile.reference == mondrian_core::VisualSourceReference::Unbound {
                        Some(tile.offset)
                    } else {
                        Some(tile.effective_reference().ok()?.retime()?.time_offset)
                    }
                })
                .fold(
                    EffectTemporalInputExtent::CURRENT_FRAME,
                    |extent, offset| {
                        extent.merge(crate::graph::temporal_input_extent_for_sample_offset(
                            offset,
                        ))
                    },
                );
            EffectExecutionContract { temporal_input, ..contract }
        }
        _ if contract.topology == EffectGraphTopology::GeneralDag => {
            // A fixed bank of independent visual sources is sampled in
            // parallel. Merge offsets, never accumulate one port onto another.
            let temporal_input = effect
                .properties
                .iter()
                .filter_map(|(_, property)| match property.static_value() {
                    PropertyValue::VisualSource(reference) => reference.retime(),
                    _ => None,
                })
                .fold(
                    contract.temporal_input,
                    |extent, retime| {
                        extent.merge(crate::graph::temporal_input_extent_for_sample_offset(
                            retime.time_offset,
                        ))
                    },
                );
            EffectExecutionContract { temporal_input, ..contract }
        }
        _ => return definition,
    };
    if specialized == contract {
        return definition;
    }
    Arc::new(definition.as_ref().clone().with_execution_contract(specialized))
}

fn time_displacement_author_extent(
    effect: &EffectNode,
    frame: Option<EffectFrameContext>,
) -> EffectTemporalInputExtent {
    let parameter =
        |key| effect.effect_type.parameter_id(key).expect("time displacement parameter");
    let maximum = parameter("max_displacement_time");
    let animated = effect.properties.iter().any(|(_, property)| {
        property.descriptor.parameter_id() == &maximum
            && property.is_enabled()
            && property.is_animated()
    });
    if !animated && effect.evaluate_f32_parameter(&maximum, TimelineTime::ZERO, 1.) == 0. {
        return EffectTemporalInputExtent::CURRENT_FRAME;
    }
    let Some(frame) = frame else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let span = crate::EffectTemporalSpan::Finite(frame.available_range().duration);
    let owner = EffectTemporalInputExtent { past: span, future: span };
    effect
        .evaluate_visual_source_parameter(&parameter("map_source"))
        .and_then(mondrian_core::VisualSourceReference::retime)
        .map_or(owner, |retime| {
            owner.merge(crate::graph::temporal_input_extent_for_sample_offset(
                retime.time_offset,
            ))
        })
}

fn posterize_time_author_time_extent(effect: &EffectNode) -> EffectTemporalInputExtent {
    let frame_rate = effect
        .effect_type
        .parameter_id("frame_rate")
        .expect("builtin posterize time parameter");
    let animated = effect.properties.iter().any(|(_, property)| {
        *property.descriptor.parameter_id() == frame_rate
            && property.is_enabled()
            && property.is_animated()
    });
    // An animated rate can ask for any held step, and the slowest authored rate
    // is the largest one, so it is the worst case the contract must cover.
    let frames_per_second = if animated {
        crate::POSTERIZE_TIME_MIN_RATE
    } else {
        f64::from(effect.evaluate_f32_parameter(
            &frame_rate,
            TimelineTime::ZERO,
            crate::POSTERIZE_TIME_DEFAULT_RATE as f32,
        ))
    };
    let Ok(grade) = crate::PosterizeTimeGrade::new(frames_per_second) else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let Ok(step) = grade.step() else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    let Ok(lookback) = TimelineTime::new(-step.numerator(), step.denominator()) else {
        return EffectTemporalInputExtent::UNBOUNDED;
    };
    crate::graph::temporal_input_extent_for_sample_offset(lookback)
}

fn echo_author_time_extent(effect: &EffectNode) -> EffectTemporalInputExtent {
    let id = |key| effect.effect_type.parameter_id(key).expect("builtin Echo parameter");
    let time = id("echo_time");
    let count = id("echo_count");
    let animated = |parameter| {
        effect.properties.iter().any(|(_, property)| {
            property.descriptor.parameter_id() == parameter
                && property.is_enabled()
                && property.is_animated()
        })
    };
    let count = if animated(&count) {
        crate::ECHO_MAX_TAPS
    } else {
        effect
            .evaluate_f32_parameter(&count, TimelineTime::ZERO, crate::ECHO_DEFAULT_COUNT as f32)
            .round()
            .max(0.0)
            .min(crate::ECHO_MAX_TAPS as f32) as u32
    };
    let extent = |step: f32| {
        crate::echo_offset(f64::from(step) * f64::from(count))
            .map(crate::graph::temporal_input_extent_for_sample_offset)
            .unwrap_or(EffectTemporalInputExtent::UNBOUNDED)
    };
    if animated(&time) {
        extent(-crate::ECHO_MAX_TIME_SECONDS).merge(extent(crate::ECHO_MAX_TIME_SECONDS))
    } else {
        extent(effect.evaluate_f32_parameter(
            &time,
            TimelineTime::ZERO,
            crate::ECHO_DEFAULT_TIME_SECONDS,
        ))
    }
}

fn evaluate_instances(
    instances: &[PreparedEffectInstance],
    working_color_space: WorkingColorSpace,
    frame_context: Option<EffectFrameContext>,
    time: TimelineTime,
    masks: &Arc<[MaskComponent]>,
    auxiliary: &AuxiliaryEvaluation,
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    let mut builder = EffectGraphBuilderState::new();
    builder.set_auxiliary_preview_sources(auxiliary.preview, Arc::clone(&auxiliary.unavailable));
    builder.set_auxiliary_masks(Arc::clone(masks), time);
    let mut stage_bindings = Vec::with_capacity(instances.len());
    for (stage_index, instance) in instances.iter().enumerate() {
        stage_bindings.push(
            evaluate_instance_into_builder(
                instance,
                stage_index,
                working_color_space,
                frame_context,
                time,
                &mut builder,
            )?
            .with_origin(Some(EffectStageOrigin::Stack { index: stage_index })),
        );
    }
    Ok(EvaluatedEffectGraph {
        graph: builder.finish(),
        stage_bindings: stage_bindings.into(),
    })
}

fn evaluate_instance_into_builder(
    instance: &PreparedEffectInstance,
    stage_index: usize,
    working_color_space: WorkingColorSpace,
    frame_context: Option<EffectFrameContext>,
    time: TimelineTime,
    builder: &mut EffectGraphBuilderState,
) -> Result<CompiledEffectStageBinding, EffectGraphBuildError> {
    let effect_key = instance.effect.effect_type.key();
    let input_value = builder.current_output();
    let mut staged = builder.clone();
    staged.clear_missing_auxiliary_preview_request();
    let checkpoint = staged.checkpoint();
    staged.set_active_domain_contract(instance.definition.color_domain_contract());
    let context = EffectEvalContext { time, working_color_space, frame_context };
    match catch_unwind(AssertUnwindSafe(|| {
        (instance.evaluator.evaluator())(&instance.effect, context, &mut staged)
    })) {
        Ok(Ok(())) => {
            let auxiliary_sources = staged.auxiliary_sources_since(checkpoint);
            if auxiliary_sources.iter().any(|source| {
                source.effect_id() != instance.effect.id
                    || instance.effect.evaluate_visual_source_parameter(source.parameter_id())
                        != Some(source.authored_reference())
            }) {
                return Err(EffectGraphBuildError::InvalidAuthorState {
                    effect_key,
                    effect_id: instance.effect.id,
                    reason: "auxiliary source does not belong to the frozen Effect parameter"
                        .into(),
                });
            }
            let sampled = sample_binary_parameters(instance.binary_parameters.as_deref(), time);
            let binary_parameters = sampled.as_ref().or(instance.binary_parameters.as_ref());
            staged.bind_custom_runtime_owner_since(
                checkpoint,
                instance.definition.key(),
                instance.effect.id,
                instance.definition.definition_registry_revision(),
                instance.definition.extension_contract(),
                frame_context.map(EffectFrameContext::project_geometry),
                binary_parameters,
            );
            if !staged.satisfies_topology_since(
                checkpoint,
                instance.definition.execution_contract().topology,
            ) {
                return Err(EffectGraphBuildError::TopologyContractViolation {
                    effect_key,
                    effect_id: instance.effect.id,
                });
            }
            let contract = instance.definition.execution_contract();
            let binding_contract = if matches!(
                instance.effect.effect_type,
                crate::EffectType::Crop
                    | crate::EffectType::Vignette
                    | crate::EffectType::ColorWheel
                    | crate::EffectType::Qualifier
                    | crate::EffectType::LumaKey
                    | crate::EffectType::ChromaKey
                    | crate::EffectType::GamutCompression
                    | crate::EffectType::Grain
                    | crate::EffectType::HighlightRecovery
            ) {
                staged.dialect_execution_contract_since(checkpoint, contract)
            } else {
                staged
                    .validate_execution_contract_since(checkpoint, contract)
                    .map(|requirements| {
                        // The definition covers every legal radius. Only specialize
                        // after strict validation, preserving all backend guarantees
                        // and the conservative envelopes of unrelated definitions.
                        match instance.effect.effect_type {
                            crate::EffectType::GaussianBlur
                            | crate::EffectType::BoxBlur
                            | crate::EffectType::DirectionalBlur => EffectExecutionContract {
                                roi_propagation: requirements.roi_from_effect_input,
                                ..contract
                            },
                            _ => contract,
                        }
                    })
            }
            .map_err(|violation| {
                EffectGraphBuildError::ExecutionContractViolation {
                    effect_key: effect_key.clone(),
                    effect_id: instance.effect.id,
                    violation: Box::new(violation),
                }
            })?;
            // An identity three-way grade emits no op but retains the same
            // FullFrame contract as a keyed grade.
            let binding_contract = if instance.effect.effect_type == crate::EffectType::ColorWheel
                && staged.node_ids_since(checkpoint).is_empty()
            {
                EffectExecutionContract {
                    roi_propagation: EffectRoiPropagation::FullFrame,
                    ..contract
                }
            } else {
                binding_contract
            };
            let mut binding = CompiledEffectStageBinding::new(
                stage_index,
                binding_contract,
                input_value,
                staged.current_output(),
                staged.node_ids_since(checkpoint),
            )
            .with_auxiliary_sources(auxiliary_sources)
            .with_input_history(staged.input_history_since(checkpoint))
            .with_native_mask_pipeline(if !instance.definition.is_registered_builtin() {
                None
            } else if fill_may_use_masks(&instance.effect) {
                Some(crate::graph::NativeMaskPipeline::Fill)
            } else if object_removal_may_use_masks(&instance.effect) {
                Some(crate::graph::NativeMaskPipeline::ObjectRemoval)
            } else {
                None
            })
            // These definitions declare the full animation envelope. Each sampled
            // graph carries its active time edges or bypasses the stage entirely.
            .with_explicit_primary_history(
                instance.definition.is_registered_builtin()
                    && matches!(
                        instance.effect.effect_type,
                        crate::EffectType::Denoise
                            | crate::EffectType::TimeDisplacement
                            | crate::EffectType::Stabilizer
                    ),
            );
            if binding.contract().state_model == EffectStateModel::StatefulSequential {
                binding.sequential_sample = frame_context.map(|context| Arc::new((context, time)));
            }
            *builder = staged;
            Ok(binding)
        }
        Ok(Err(error)) => {
            if staged.auxiliary_preview_enabled()
                && let EffectGraphBuildError::MissingAuxiliaryInput {
                    effect_key,
                    effect_id,
                    parameter_id,
                    slot,
                } = &error
                && let Some(request) = staged.missing_auxiliary_preview_request()
                && *effect_id == instance.effect.id
                && *effect_key == instance.effect.effect_type.key()
                && request.effect_id == *effect_id
                && request.parameter_id == *parameter_id
                && request.slot == *slot
                && instance.effect.evaluate_visual_source_parameter(parameter_id)
                    == Some(request.authored_reference)
            {
                let cause = if request.reference == mondrian_core::VisualSourceReference::Unbound {
                    crate::AuxiliaryPreviewFallbackCause::Unbound
                } else {
                    crate::AuxiliaryPreviewFallbackCause::Unavailable
                };
                return Ok(CompiledEffectStageBinding::new(
                    stage_index,
                    EffectExecutionContract::IDENTITY,
                    input_value,
                    input_value,
                    Arc::<[EffectGraphNodeId]>::from([]),
                )
                .with_auxiliary_preview_fallback(Some(
                    crate::AuxiliaryPreviewFallback::new(
                        request.effect_id,
                        request.parameter_id.clone(),
                        request.reference,
                        cause,
                    ),
                )));
            }
            Err(error)
        }
        Err(_) => {
            crate::extension_contract::record_extension_runtime_failure(
                instance.definition.key(),
                instance.definition.definition_registry_revision(),
                instance.definition.extension_contract(),
                "effect graph builder panicked",
            );
            Err(EffectGraphBuildError::BuilderPanicked {
                effect_key,
                effect_id: instance.effect.id,
            })
        }
    }
}

#[derive(Debug)]
struct PreparedGradeGraphInner {
    author_graph: GradeGraph,
    stack: PreparedEffectStack,
    effect_instances: HashMap<EffectId, usize>,
    execution_envelope: EffectExecutionEnvelope,
    zero_evaluation: EvaluatedEffectGraph,
}

/// Definition-bound, resource-prepared grade authoring DAG.
///
/// Clones share the complete immutable preparation, allowing many Clip/group
/// assignments to reference one shared grade without multiplying LUTs,
/// evaluators, or zero-time topology state.
#[derive(Clone, Debug)]
pub struct PreparedGradeGraph {
    inner: Arc<PreparedGradeGraphInner>,
}

impl PreparedGradeGraph {
    /// Prepare one closed grade graph through an uncached LUT owner.
    pub fn prepare(
        graph: &GradeGraph,
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_with_lut_cache(graph, working_color_space, &LutPreparationCache::uncached())
    }

    /// Prepare one closed grade graph through the caller's bounded LUT cache.
    pub fn prepare_with_lut_cache(
        graph: &GradeGraph,
        working_color_space: WorkingColorSpace,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_with_resources(
            graph,
            working_color_space,
            EffectPreparationContext::new(lut_cache),
            false,
        )
    }

    /// Prepare a Preview-only grade whose missing typed source can be an advisory identity.
    pub fn prepare_for_auxiliary_preview_with_lut_cache(
        graph: &GradeGraph,
        working_color_space: WorkingColorSpace,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_with_resources(
            graph,
            working_color_space,
            EffectPreparationContext::new(lut_cache),
            true,
        )
    }

    /// Prepare a grade using the render owner's immutable project resources.
    pub fn prepare_with_resources(
        graph: &GradeGraph,
        working_color_space: WorkingColorSpace,
        resources: EffectPreparationContext<'_>,
        auxiliary_preview: bool,
    ) -> Result<Self, EffectGraphBuildError> {
        graph.validate_author_state().map_err(|error| {
            EffectGraphBuildError::GradeGraphInvalidAuthorState {
                output_node_id: graph.output,
                reason: error.to_string(),
            }
        })?;
        let effects = graph
            .nodes
            .iter()
            .filter_map(|node| match &node.kind {
                GradeGraphNodeKind::Effect { effect, .. } => Some(effect.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        let stack = PreparedEffectStack::prepare_with_optional_frame_context(
            &effects,
            working_color_space,
            None,
            resources,
            &[],
            auxiliary_preview,
        )?;
        let effect_instances = stack
            .instances
            .iter()
            .enumerate()
            .map(|(index, instance)| (instance.effect.id, index))
            .collect::<HashMap<_, _>>();
        let zero_evaluation = evaluate_grade_graph(
            graph,
            &stack,
            &effect_instances,
            working_color_space,
            TimelineTime::ZERO,
            &[],
        )?;
        prepare_effect_graph_topology(&zero_evaluation.graph)
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        let execution_envelope = execution_envelope_for_bindings(&zero_evaluation.stage_bindings)?;
        Ok(Self {
            inner: Arc::new(PreparedGradeGraphInner {
                author_graph: graph.clone(),
                stack,
                effect_instances,
                execution_envelope,
                zero_evaluation,
            }),
        })
    }

    fn evaluate_with_stage_bindings_and_sources(
        &self,
        time: TimelineTime,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
        if time == TimelineTime::ZERO && unavailable.is_empty() {
            return Ok(self.inner.zero_evaluation.clone());
        }
        evaluate_grade_graph(
            &self.inner.author_graph,
            &self.inner.stack,
            &self.inner.effect_instances,
            self.inner.stack.working_color_space,
            time,
            unavailable,
        )
    }

    /// Definition-stage execution contract for this shared grade.
    pub fn execution_envelope(&self) -> &EffectExecutionEnvelope {
        &self.inner.execution_envelope
    }

    /// Process-local definition and immutable-resource cache identity.
    pub fn dependency_identity(&self) -> EffectProgramDependencyIdentity {
        dependency_identity(&self.inner.stack)
    }

    pub fn has_external_dependencies(&self) -> bool {
        self.inner.stack.has_external_dependencies()
    }

    pub fn dependencies_are_current(&self) -> Result<bool, EffectDependencyCheckError> {
        dependencies_are_current_for_stack(&self.inner.stack)
    }

    pub fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of::<PreparedGradeGraphInner>())
            .saturating_add(self.inner.stack.retained_bytes_estimate())
            .saturating_add(
                serde_json::to_vec(&self.inner.author_graph)
                    .map_or(4096, |bytes| bytes.len().max(4096)),
            )
            .saturating_add(self.inner.zero_evaluation.graph.retained_bytes_estimate())
            .saturating_add(
                self.inner
                    .zero_evaluation
                    .stage_bindings
                    .iter()
                    .map(|binding| {
                        std::mem::size_of::<CompiledEffectStageBinding>()
                            .saturating_add(binding.heap_bytes_estimate())
                    })
                    .fold(0usize, usize::saturating_add),
            )
    }
}

fn evaluate_grade_graph(
    graph: &GradeGraph,
    stack: &PreparedEffectStack,
    effect_instances: &HashMap<EffectId, usize>,
    working_color_space: WorkingColorSpace,
    time: TimelineTime,
    unavailable: &[mondrian_core::VisualSourceReference],
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    evaluate_grade_graph_output(
        graph,
        graph.output,
        stack,
        effect_instances,
        working_color_space,
        time,
        unavailable,
    )
}

fn evaluate_grade_graph_output(
    graph: &GradeGraph,
    output_node: GradeGraphNodeId,
    stack: &PreparedEffectStack,
    effect_instances: &HashMap<EffectId, usize>,
    working_color_space: WorkingColorSpace,
    time: TimelineTime,
    unavailable: &[mondrian_core::VisualSourceReference],
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    let nodes = graph.nodes.iter().map(|node| (node.id, node)).collect::<HashMap<_, _>>();
    let mut builder = EffectGraphBuilderState::new();
    builder.set_auxiliary_preview_sources(stack.auxiliary_preview, unavailable.into());
    let mut outputs = HashMap::with_capacity(nodes.len());
    let mut bindings = Vec::with_capacity(effect_instances.len());
    let output = evaluate_grade_node(
        output_node,
        &nodes,
        stack,
        effect_instances,
        working_color_space,
        time,
        &mut builder,
        &mut outputs,
        &mut bindings,
    )?;
    builder.set_current_output(output);
    Ok(EvaluatedEffectGraph {
        graph: builder.finish(),
        stage_bindings: bindings.into(),
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_grade_node(
    node_id: GradeGraphNodeId,
    nodes: &HashMap<GradeGraphNodeId, &mondrian_core::GradeGraphNode>,
    stack: &PreparedEffectStack,
    effect_instances: &HashMap<EffectId, usize>,
    working_color_space: WorkingColorSpace,
    time: TimelineTime,
    builder: &mut EffectGraphBuilderState,
    outputs: &mut HashMap<GradeGraphNodeId, EffectGraphNodeId>,
    bindings: &mut Vec<CompiledEffectStageBinding>,
) -> Result<EffectGraphNodeId, EffectGraphBuildError> {
    if let Some(output) = outputs.get(&node_id) {
        return Ok(*output);
    }
    let node = nodes.get(&node_id).ok_or(EffectGraphBuildError::InvalidGraph)?;
    let output = match &node.kind {
        GradeGraphNodeKind::Input => builder.source(),
        GradeGraphNodeKind::Effect { input, effect } => {
            let input = evaluate_grade_node(
                *input,
                nodes,
                stack,
                effect_instances,
                working_color_space,
                time,
                builder,
                outputs,
                bindings,
            )?;
            let Some(instance_index) = effect_instances.get(&effect.id).copied() else {
                outputs.insert(node_id, input);
                return Ok(input);
            };
            builder.set_current_output(input);
            let binding = evaluate_instance_into_builder(
                &stack.instances[instance_index],
                bindings.len(),
                working_color_space,
                stack.frame_context,
                time,
                builder,
            )?;
            let output = binding.output_value();
            bindings
                .push(binding.with_origin(Some(EffectStageOrigin::GradeLocal { node: node_id })));
            output
        }
        GradeGraphNodeKind::Parallel { inputs, blend_mode, opacity } => {
            let mut evaluated = Vec::with_capacity(inputs.len());
            for input in inputs {
                evaluated.push(evaluate_grade_node(
                    *input,
                    nodes,
                    stack,
                    effect_instances,
                    working_color_space,
                    time,
                    builder,
                    outputs,
                    bindings,
                )?);
            }
            let input = evaluated.first().copied().ok_or(EffectGraphBuildError::InvalidGraph)?;
            let output = builder.add_multi_input(evaluated, *blend_mode, *opacity);
            bindings.push(CompiledEffectStageBinding::new(
                bindings.len(),
                grade_graph_composite_contract(),
                input,
                output,
                [output],
            ));
            output
        }
        GradeGraphNodeKind::Layer { base, overlay, blend_mode, opacity } => {
            let base = evaluate_grade_node(
                *base,
                nodes,
                stack,
                effect_instances,
                working_color_space,
                time,
                builder,
                outputs,
                bindings,
            )?;
            let overlay = evaluate_grade_node(
                *overlay,
                nodes,
                stack,
                effect_instances,
                working_color_space,
                time,
                builder,
                outputs,
                bindings,
            )?;
            let output = builder.add_blend(base, overlay, *blend_mode, *opacity);
            bindings.push(CompiledEffectStageBinding::new(
                bindings.len(),
                grade_graph_composite_contract(),
                base,
                output,
                [output],
            ));
            output
        }
    };
    outputs.insert(node_id, output);
    Ok(output)
}

fn execution_envelope_for_bindings(
    bindings: &[CompiledEffectStageBinding],
) -> Result<EffectExecutionEnvelope, EffectGraphBuildError> {
    let mut aggregate = EffectExecutionContract::IDENTITY;
    let mut stages = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let contract = binding.contract();
        aggregate = aggregate.compose(contract).map_err(|error| {
            EffectGraphBuildError::InvalidExecutionContract { reason: error.to_string() }
        })?;
        stages.push(contract);
    }
    Ok(EffectExecutionEnvelope::new(aggregate, stages))
}

fn grade_graph_composite_contract() -> EffectExecutionContract {
    EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::GeneralDag,
    }
}

/// Cache identity beyond Sequence revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectProgramDependencyIdentity {
    /// Process-local definition/extension registry revision.
    pub definition_registry_revision: u64,
    /// Stable digest of every retained immutable resource identity.
    pub resource_fingerprint: [u8; 32],
}

#[derive(Debug, Clone)]
struct PreparedEffectProgramInner {
    stack: PreparedEffectStack,
    masks: Arc<[MaskComponent]>,
    grade_before: Arc<[PreparedGradeGraph]>,
    grade_after: Arc<[PreparedGradeGraph]>,
    execution_envelope: EffectExecutionEnvelope,
    dependency_identity: EffectProgramDependencyIdentity,
    zero_topology: Arc<PreparedEffectGraphTopology>,
    zero_compiled: Arc<CompiledEffectGraph>,
    auxiliary_unavailable: Arc<[mondrian_core::VisualSourceReference]>,
    origin_family: Arc<()>,
}

/// Resource-bound effect and mask program shared by Preview and Export.
#[derive(Clone, Debug)]
pub struct PreparedEffectProgram {
    inner: Arc<PreparedEffectProgramInner>,
}

/// Read-only capability for one Definition's entering value in one immutable
/// program. Assignment and grade-node provenance distinguish repeated uses of
/// the same authored EffectId. No native instance or second cache is owned here.
#[derive(Clone, Debug)]
pub struct PreparedEffectInput {
    program: PreparedEffectProgram,
    origin: EffectStageOrigin,
}

impl PreparedEffectInput {
    /// Audit only the author-controlled picture references entering this
    /// stack stage. The history visitor must stop *before* the consumer:
    /// neither its own requests nor downstream retimes affect its input.
    pub fn visit_stack_input_sources(
        &self,
        mut visit: impl FnMut(mondrian_core::VisualSourceReference),
    ) -> Result<(), EffectGraphBuildError> {
        let EffectStageOrigin::Stack { index } = self.origin else {
            return Err(EffectGraphBuildError::InvalidGraph);
        };
        self.program.visit_visual_source_windows_until(
            Some(index),
            None,
            |reference, _, _, _, _| visit(reference),
        )
    }

    /// Tracked foregrounds belonging to this exact Object Removal stage.
    /// The entering graph has no downstream mask nodes, so hold the author's
    /// immutable tracks rather than re-evaluating a consumer recursively.
    pub fn clean_plate_occlusion(&self) -> Option<crate::clean_plate::CleanPlateOcclusion<'_>> {
        let EffectStageOrigin::Stack { index } = self.origin else {
            return None;
        };
        let instance = self.program.inner.stack.instances.get(index)?;
        // Program masks are filtered to Clip coverage. The author stack owns
        // every target, including masks scoped exclusively to this effect.
        crate::clean_plate::CleanPlateOcclusion::new(
            &instance.effect,
            &self.program.inner.stack.masks,
        )
    }

    /// Exact Definition position, including any shared grade assignment.
    pub const fn origin(&self) -> EffectStageOrigin {
        self.origin
    }

    /// Match this input's exact frozen author program across Preview source views.
    pub fn belongs_to_author_program(&self, program: &PreparedEffectProgram) -> bool {
        Arc::ptr_eq(
            &self.program.inner.origin_family,
            &program.inner.origin_family,
        )
    }

    /// Reevaluate only upstream dependencies at exact Clip author time. The
    /// waiting Definition and downstream builders/processors are never called.
    pub fn evaluate(
        &self,
        time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>, EffectGraphBuildError> {
        let mut evaluation = evaluate_input_pipeline(&self.program.inner, self.origin, time)?;
        self.program.canonicalize_origins(&mut evaluation)?;
        let envelope = execution_envelope_for_bindings(&evaluation.stage_bindings)?;
        let topology = prepare_effect_graph_topology(&evaluation.graph)
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        topology
            .bind_with_execution_bindings(evaluation.graph, envelope, evaluation.stage_bindings)
            .ok_or(EffectGraphBuildError::InvalidGraph)
    }
}

// Both motion filters visit adjacent integral shifts of the entering
// instant, including at a fractional owner phase. Reuse the same boundary
// admission as the pixel evaluator so neither handle nor trim is crossed.
fn motion_source_window(
    effect: &EffectNode,
    frame: EffectFrameContext,
    support: EffectTemporalInputExtent,
    first: TimelineTime,
    last: TimelineTime,
) -> Result<(TimelineTime, TimelineTime), EffectGraphBuildError> {
    use crate::{motion_window::MotionWindow, EffectTemporalSpan};
    let invalid =
        |error: mondrian_core::TimelineTimeError| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason: error.to_string(),
        };
    let count = |span| match span {
        EffectTemporalSpan::None => Ok(0),
        EffectTemporalSpan::Finite(delta) => delta
            .to_frame_position(frame.frame_rate(), mondrian_core::FrameRounding::Ceil)
            .map(|position| position.frame as usize),
        EffectTemporalSpan::Unbounded => Err(mondrian_core::TimelineTimeError::Overflow),
    };
    let early = MotionWindow::resolve(frame, first, count(support.past).map_err(invalid)?, 0)
        .map_err(invalid)?;
    let late = MotionWindow::resolve(frame, last, 0, count(support.future).map_err(invalid)?)
        .map_err(invalid)?;
    Ok((
        first.checked_add(early.shifts()[0]).map_err(invalid)?,
        last.checked_add(late.shifts()[late.shifts().len() - 1]).map_err(invalid)?,
    ))
}

/// Additional author-grid samples needed by a downstream Clip history effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EffectVisualSourceWindow {
    Selected,
    ClipStart(usize),
    WholeClip,
    /// Bounds arbitrary sub-frame instants, including the final fractional cell.
    ContinuousClip,
}

impl PreparedEffectProgram {
    /// Conservative history needed for earlier stages of this Clip.
    pub fn input_history_extent(
        &self,
    ) -> Result<EffectTemporalInputExtent, crate::EffectExecutionContractError> {
        // A cut (always the first sample) deliberately emits no history edge.
        // Range admission needs the authored envelope even at that sample.
        let inner = &self.inner;
        let adaptive = inner
            .grade_before
            .iter()
            .chain(inner.grade_after.iter())
            .flat_map(|grade| grade.inner.stack.instances.iter())
            .chain(inner.stack.instances.iter())
            .filter(|instance| instance.effect.effect_type == crate::EffectType::Stabilizer)
            .try_fold(
                EffectTemporalInputExtent::CURRENT_FRAME,
                |extent, instance| {
                    extent.accumulate(instance.definition.execution_contract().temporal_input)
                },
            )?;
        self.inner
            .zero_compiled
            .stage_bindings()
            .iter()
            .try_fold(adaptive, |total, stage| {
                let local = stage.input_history().iter().fold(
                    EffectTemporalInputExtent::CURRENT_FRAME,
                    |extent, sample| {
                        extent.merge(crate::graph::temporal_input_extent_for_sample_offset(
                            sample.offset(),
                        ))
                    },
                );
                total.accumulate(local)
            })
    }

    /// Visit the frozen, bound VisualSource addresses of enabled stages.
    ///
    /// Range capture is conservative across dynamic graph builders. An
    /// address can become active at any sample without changing its authored
    /// value, so a single compiled graph's slots are insufficient here.
    pub fn visit_authored_visual_sources(
        &self,
        mut visit: impl FnMut(mondrian_core::VisualSourceReference),
    ) -> Result<(), EffectGraphBuildError> {
        let mut sources = Vec::new();
        self.visit_visual_source_history(|reference, _, _| sources.push(reference))?;
        // Preserve the established forward author traversal for callers
        // that only need the selected addresses.
        for source in sources.into_iter().rev() {
            visit(source);
        }
        Ok(())
    }

    /// Visit a source and the earliest downstream history offset that may reach it.
    pub fn visit_visual_source_history(
        &self,
        mut visit: impl FnMut(
            mondrian_core::VisualSourceReference,
            TimelineTime,
            EffectTemporalInputExtent,
        ),
    ) -> Result<(), EffectGraphBuildError> {
        self.visit_visual_source_windows(|reference, offset, temporal, _| {
            visit(reference, offset, temporal)
        })
    }

    /// Visit upstream sources together with the author-grid windows that consume them.
    pub fn visit_visual_source_windows(
        &self,
        mut visit: impl FnMut(
            mondrian_core::VisualSourceReference,
            TimelineTime,
            EffectTemporalInputExtent,
            EffectVisualSourceWindow,
        ),
    ) -> Result<(), EffectGraphBuildError> {
        self.visit_visual_source_windows_in_range(None, |reference, offset, temporal, window, _| {
            visit(reference, offset, temporal, window)
        })
    }

    /// Audit a closed range of Clip-local output instants. The last callback
    /// argument is the projected Clip-local input interval, before any
    /// additional history/offset. No traversal here requests a pixel.
    pub fn visit_visual_source_windows_in_range(
        &self,
        selected: Option<(TimelineTime, TimelineTime)>,
        visit: impl FnMut(
            mondrian_core::VisualSourceReference,
            TimelineTime,
            EffectTemporalInputExtent,
            EffectVisualSourceWindow,
            Option<(TimelineTime, TimelineTime)>,
        ),
    ) -> Result<(), EffectGraphBuildError> {
        self.visit_visual_source_windows_until(None, selected, visit)
    }

    fn visit_visual_source_windows_until(
        &self,
        stack_end: Option<usize>,
        mut selected: Option<(TimelineTime, TimelineTime)>,
        mut visit: impl FnMut(
            mondrian_core::VisualSourceReference,
            TimelineTime,
            EffectTemporalInputExtent,
            EffectVisualSourceWindow,
            Option<(TimelineTime, TimelineTime)>,
        ),
    ) -> Result<(), EffectGraphBuildError> {
        let inner = &self.inner;
        let stack = match stack_end {
            Some(end) => {
                inner.stack.instances.get(..end).ok_or(EffectGraphBuildError::InvalidGraph)?
            }
            None => &inner.stack.instances[..],
        };
        let instances = inner
            .grade_before
            .iter()
            .flat_map(|grade| grade.inner.stack.instances.iter())
            .chain(stack.iter())
            .chain(
                inner
                    .grade_after
                    .iter()
                    .filter(|_| stack_end.is_none())
                    .flat_map(|grade| grade.inner.stack.instances.iter()),
            );
        let mut downstream = TimelineTime::ZERO;
        let mut echo = EffectTemporalInputExtent::CURRENT_FRAME;
        let mut window = EffectVisualSourceWindow::Selected;
        for instance in instances.rev() {
            // The inactive image reference remains authored for switching back.
            if crate::effect::uses_source_z(&instance.effect) {
                continue;
            }
            if instance.effect.effect_type == crate::EffectType::TimeDisplacement
                && instance.definition.execution_contract().temporal_input
                    == EffectTemporalInputExtent::CURRENT_FRAME
            {
                continue;
            }
            let effect = &instance.effect;
            if effect.effect_type == crate::EffectType::Stabilizer {
                downstream = downstream
                    .checked_add(crate::effect::stabilizer::history_limit(effect))
                    .map_err(|error| EffectGraphBuildError::InvalidAuthorState {
                        effect_key: effect.effect_type.key(),
                        effect_id: effect.id,
                        reason: error.to_string(),
                    })?;
                continue;
            }
            if effect.effect_type == crate::EffectType::Timewarp {
                // An absolute retime replaces the downstream time domain.
                // Extra downstream reads can lie inside or outside the selected
                // interval. In that case use the complete available owner grid.
                let input = selected.filter(|_| {
                    downstream.is_zero()
                        && echo == EffectTemporalInputExtent::CURRENT_FRAME
                        && window == EffectVisualSourceWindow::Selected
                });
                if let Some(frame) = self.frame_context() {
                    if let Some(mapped) =
                        crate::effect::timewarp::source_window(effect, frame, input)?
                    {
                        if selected.is_some() {
                            selected = Some(mapped);
                            downstream = TimelineTime::ZERO;
                            echo = EffectTemporalInputExtent::CURRENT_FRAME;
                            window = EffectVisualSourceWindow::Selected;
                        } else {
                            window = window.max(EffectVisualSourceWindow::WholeClip);
                        }
                    }
                } else {
                    window = window.max(EffectVisualSourceWindow::WholeClip);
                }
                if crate::effect::timewarp::uses_layers(effect) {
                    for reference in crate::effect::timewarp::layer_references(effect) {
                        visit(reference, downstream, echo, window, selected);
                    }
                }
                continue;
            }
            if matches!(
                effect.effect_type,
                crate::EffectType::MotionBlur | crate::EffectType::MotionDeblur
            ) {
                let support = instance.definition.execution_contract().temporal_input;
                if support != EffectTemporalInputExtent::CURRENT_FRAME {
                    if let (Some(frame), Some((first, last))) = (self.frame_context(), selected)
                        && downstream.is_zero()
                        && echo == EffectTemporalInputExtent::CURRENT_FRAME
                        && window == EffectVisualSourceWindow::Selected
                    {
                        selected = Some(motion_source_window(effect, frame, support, first, last)?);
                    } else {
                        echo = echo.accumulate(support).map_err(|error| {
                            EffectGraphBuildError::InvalidAuthorState {
                                effect_key: effect.effect_type.key(),
                                effect_id: effect.id,
                                reason: error.to_string(),
                            }
                        })?;
                    }
                }
                continue;
            }
            if instance.effect.effect_type == crate::EffectType::VideoCollage {
                let mut local = TimelineTime::ZERO;
                let invalid = |reason| EffectGraphBuildError::InvalidAuthorState {
                    effect_key: instance.effect.effect_type.key(),
                    effect_id: instance.effect.id,
                    reason,
                };
                let sources = crate::video_collage::video_collage_sources(&instance.effect)
                    .map_err(|error| invalid(error.to_string()))?;
                for tile in sources.tiles.into_iter().rev() {
                    let reference =
                        tile.effective_reference().map_err(|error| invalid(error.to_string()))?;
                    if reference == mondrian_core::VisualSourceReference::Unbound {
                        local = local.min(tile.offset);
                    } else {
                        visit(reference, downstream, echo, window, selected);
                    }
                }
                downstream =
                    downstream.checked_add(local).map_err(|error| invalid(error.to_string()))?;
            } else {
                let properties = instance.effect.properties.iter().collect::<Vec<_>>();
                for (_, property) in properties.into_iter().rev() {
                    if let mondrian_core::PropertyValue::VisualSource(reference) =
                        property.static_value()
                        && *reference != mondrian_core::VisualSourceReference::Unbound
                    {
                        // Only the driving port observes history. Materials,
                        // the entering image and upstream ports keep their
                        // original dependency windows.
                        let (source_window, interval) =
                            if crate::simulation_history::observes_history(
                                &effect.effect_type,
                                property.descriptor.parameter_id(),
                            ) {
                                if let Some((a, b)) = selected
                                    && window == EffectVisualSourceWindow::Selected
                                    && downstream.is_zero()
                                    && echo == EffectTemporalInputExtent::CURRENT_FRAME
                                {
                                    let start = self
                                        .frame_context()
                                        .map_or(TimelineTime::ZERO, |f| f.available_range().start);
                                    (window, Some((start.min(a.min(b)), start.max(a.max(b)))))
                                } else {
                                    (EffectVisualSourceWindow::ContinuousClip, selected)
                                }
                            } else {
                                (window, selected)
                            };
                        visit(*reference, downstream, echo, source_window, interval);
                    }
                }
                if instance.effect.effect_type == crate::EffectType::Echo {
                    echo = echo.accumulate(echo_author_time_extent(&instance.effect)).map_err(
                        |error| EffectGraphBuildError::InvalidAuthorState {
                            effect_key: instance.effect.effect_type.key(),
                            effect_id: instance.effect.id,
                            reason: error.to_string(),
                        },
                    )?;
                }
                if instance.effect.effect_type == crate::EffectType::TimeDisplacement {
                    // Any earlier visual reference may be sampled at a time
                    // selected by the map. Only dependency auditing uses this
                    // conservative window, never image acquisition.
                    window = EffectVisualSourceWindow::ContinuousClip;
                }
                if instance.effect.effect_type == crate::EffectType::CleanPlate {
                    use mondrian_core::PropertyValue;
                    let effect = &instance.effect;
                    let id = |key| {
                        effect.effect_type.parameter_id(key).expect("builtin Clean Plate parameter")
                    };
                    let alignment =
                        effect.evaluate_enum_parameter(&id("alignment"), TimelineTime::ZERO);
                    let local = if alignment.as_deref() == Some("frozen") {
                        let limit = crate::clean_plate::CLEAN_PLATE_MAX_REFERENCES;
                        let reference_count = id("reference_count");
                        let animated = effect.properties.iter().any(|(_, property)| {
                            property.descriptor.parameter_id() == &reference_count
                                && property.is_enabled()
                                && property.is_animated()
                        });
                        let authored_count =
                            effect.evaluate_parameter(&reference_count, TimelineTime::ZERO);
                        let count = match (animated, authored_count) {
                            (false, Some(PropertyValue::Int(count)))
                                if (1..=limit as i64).contains(&count) =>
                            {
                                count as usize
                            }
                            _ => limit,
                        };
                        EffectVisualSourceWindow::ClipStart(count)
                    } else {
                        EffectVisualSourceWindow::WholeClip
                    };
                    window = window.max(local);
                }
            }
        }
        Ok(())
    }

    /// Immutable selection available for an owner to reuse during a subsequent
    /// parameter-only preparation. Source recipes remain the host's authority.
    pub fn image_input_layout(&self, effect_id: EffectId) -> Option<&PreparedEffectImageInputs> {
        self.inner
            .stack
            .image_inputs()
            .iter()
            .find(|input| input.effect_id() == effect_id)
    }

    /// Program-scoped source proof, distinct from a reusable factory selection.
    pub fn named_image_input_binding(
        &self,
        effect_id: EffectId,
    ) -> Option<&crate::EffectProcessorNamedInputBinding> {
        self.inner
            .stack
            .instances
            .iter()
            .find(|instance| instance.effect.id == effect_id)?
            .evaluator
            .named_image_inputs()
    }

    /// Select the original Definition entering value for this program's named
    /// occurrence. Foreign programs and standalone/manual named bindings have
    /// no authority here. NoImage and Grade-local inputs are not invented.
    pub fn input_for_named_processor(
        &self,
        input: &crate::EffectProcessorNamedInputBinding,
    ) -> Option<PreparedEffectInput> {
        let (index, _) = self.inner.stack.instances.iter().enumerate().find(|(_, instance)| {
            instance
                .evaluator
                .named_image_inputs()
                .is_some_and(|binding| binding.shares_origin(input))
        })?;
        Some(PreparedEffectInput {
            program: self.clone(),
            origin: EffectStageOrigin::Stack { index },
        })
    }

    /// Read the same evaluated graph's Definition-entering value for a named
    /// node. This is a dependency address, not authority for another graph/time.
    /// Both the named occurrence and emitting stage must have this program's
    /// original compiler provenance; unreachable prefix nodes remain in the IR.
    pub fn input_value_for_named_processor(
        &self,
        graph: &CompiledEffectGraph,
        node: EffectGraphNodeId,
    ) -> Option<EffectGraphNodeId> {
        let EffectGraphNodeKind::CustomSource {
            op: crate::EffectRenderOp::Custom { processor: Some(processor), .. },
            ..
        } = &graph.graph().node(node)?.kind
        else {
            return None;
        };
        let named = processor.checked_named_inputs()?;
        let (index, _) = self.inner.stack.instances.iter().enumerate().find(|(_, instance)| {
            instance
                .evaluator
                .named_image_inputs()
                .is_some_and(|binding| binding.shares_origin(named))
        })?;
        let stage = graph.stage_bindings().iter().find(|stage| {
            stage.origin() == Some(EffectStageOrigin::Stack { index })
                && stage.emitted_nodes().contains(&node)
                && self
                    .inner
                    .zero_compiled
                    .stage_bindings()
                    .iter()
                    .any(|original| original.shares_origin(stage))
        })?;
        graph.graph().node(stage.input_value())?;
        Some(stage.input_value())
    }

    /// Bind the input of a concrete Custom processor in this program's actual
    /// compiled graph. An internal node fed by another node of its Definition
    /// is deliberately refused: that value is not the Definition entering value.
    pub fn input_for_processor(
        &self,
        graph: &CompiledEffectGraph,
        node: EffectGraphNodeId,
    ) -> Option<PreparedEffectInput> {
        self.input_for_stage(graph.processor_input_stage(node)?)
    }

    /// Locate the certified binding of one enabled Clip effect, excluding grade
    /// assignments and synthetic mask stages. Never interpret a UI list index
    /// as a compiled stage position (disabled effects have no stage).
    pub fn stack_stage(&self, id: EffectId) -> Option<&CompiledEffectStageBinding> {
        let mut matches = self
            .inner
            .stack
            .instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| instance.effect.id == id);
        let (index, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.inner
            .zero_compiled
            .stage_bindings()
            .iter()
            .find(|binding| binding.origin() == Some(EffectStageOrigin::Stack { index }))
    }

    /// Bind an entering-value capability from this program's actual compiler
    /// binding. This is not an authored stack index or an EffectId lookup.
    /// Synthetic composite/mask stages and zero-input producers have no such
    /// Definition input. The returned capability retains this exact snapshot.
    /// A consumer attaching it to a processor inside a multi-node Definition
    /// must verify that processor directly consumes the stage's entering value.
    pub fn input_for_stage(
        &self,
        stage: &CompiledEffectStageBinding,
    ) -> Option<PreparedEffectInput> {
        let binding = self
            .inner
            .zero_compiled
            .stage_bindings()
            .iter()
            .find(|binding| binding.shares_origin(stage))?;
        if binding.emitted_nodes().iter().any(|id| {
            matches!(
                self.inner.zero_compiled.graph().node(*id).map(|node| &node.kind),
                Some(EffectGraphNodeKind::CustomSource { .. })
            )
        }) {
            return None;
        }
        let origin = binding.origin()?;
        if matches!(origin, EffectStageOrigin::GradeLocal { .. }) {
            return None;
        }
        Some(PreparedEffectInput { program: self.clone(), origin })
    }

    /// Rebind a certified entering value to this source-fact view of the same
    /// prepared program.
    pub fn rebind_input(&self, input: &PreparedEffectInput) -> Option<PreparedEffectInput> {
        if !input.belongs_to_author_program(self) {
            return None;
        }
        let binding = self
            .inner
            .zero_compiled
            .stage_bindings()
            .iter()
            .find(|stage| stage.origin() == Some(input.origin))?;
        self.input_for_stage(binding)
    }

    /// Resolve a stage's author position after verifying this program owns its binding.
    pub fn stage_origin(&self, stage: &CompiledEffectStageBinding) -> Option<EffectStageOrigin> {
        self.inner
            .zero_compiled
            .stage_bindings()
            .iter()
            .find(|binding| binding.shares_origin(stage))?
            .origin()
    }

    fn canonicalize_origins(
        &self,
        evaluation: &mut EvaluatedEffectGraph,
    ) -> Result<(), EffectGraphBuildError> {
        let bindings = Arc::make_mut(&mut evaluation.stage_bindings);
        for binding in bindings {
            let Some(origin) = binding.origin() else {
                continue;
            };
            let originals = self.inner.zero_compiled.stage_bindings();
            // Full-program evaluation keeps the stage ordinal. A selected
            // branch prefix may omit other branches, so match its original
            // author position instead. Origins are unique by construction:
            // stack slot or validated grade node + assignment + before/after.
            let original = originals
                .get(binding.stage_index())
                .filter(|original| original.origin() == Some(origin))
                .or_else(|| originals.iter().find(|original| original.origin() == Some(origin)))
                .ok_or(EffectGraphBuildError::InvalidGraph)?;
            binding.reuse_origin(original);
        }
        Ok(())
    }

    /// Prepare one Clip-owned effect/mask program.
    pub fn prepare(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, EffectGraphBuildError> {
        let lut_cache = LutPreparationCache::uncached();
        Self::prepare_with_lut_cache(effects, masks, working_color_space, &lut_cache)
    }

    /// Prepare one Clip-owned effect/mask program through a caller-owned,
    /// owner-scoped LUT preparation cache.
    pub fn prepare_with_lut_cache(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        working_color_space: WorkingColorSpace,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_hierarchical_with_lut_cache(
            effects,
            masks,
            &[],
            &[],
            working_color_space,
            lut_cache,
        )
    }

    /// Explicit Preview preparation. Missing typed inputs become diagnosed
    /// identities; ordinary preparation and Export remain strict.
    pub fn prepare_for_auxiliary_preview(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        working_color_space: WorkingColorSpace,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_hierarchical_for_auxiliary_preview(
            effects,
            masks,
            &[],
            &[],
            working_color_space,
            None,
            &LutPreparationCache::uncached(),
        )
    }

    /// Preview-only hierarchy. Every supplied grade must be prepared through
    /// its explicit Preview constructor; policy cannot leak through a cache hit.
    pub fn prepare_hierarchical_for_auxiliary_preview(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        grade_before: &[PreparedGradeGraph],
        grade_after: &[PreparedGradeGraph],
        working_color_space: WorkingColorSpace,
        frame_context: Option<EffectFrameContext>,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_hierarchical_with_resources(
            effects,
            masks,
            grade_before,
            grade_after,
            working_color_space,
            frame_context,
            EffectPreparationContext::new(lut_cache),
            true,
        )
    }

    /// Whether this immutable program admits Preview auxiliary substitutions.
    /// Export owners must reject this policy, even if this frame has no fallback.
    pub fn auxiliary_preview_enabled(&self) -> bool {
        self.inner.stack.auxiliary_preview
    }

    /// Prepare the canonical hierarchy around one Clip's legacy stack.
    ///
    /// `grade_before` contains group pre-Clip grades. `grade_after` contains
    /// the Clip grade followed by group post-Clip grades. Each prepared grade
    /// may be shared by arbitrarily many assignments.
    pub fn prepare_hierarchical_with_lut_cache(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        grade_before: &[PreparedGradeGraph],
        grade_after: &[PreparedGradeGraph],
        working_color_space: WorkingColorSpace,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_hierarchical_with_resources(
            effects,
            masks,
            grade_before,
            grade_after,
            working_color_space,
            None,
            EffectPreparationContext::new(lut_cache),
            false,
        )
    }

    /// Prepare a Clip-owned hierarchy with its exact sequence frame contract.
    pub fn prepare_hierarchical_with_frame_context(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        grade_before: &[PreparedGradeGraph],
        grade_after: &[PreparedGradeGraph],
        working_color_space: WorkingColorSpace,
        frame_context: EffectFrameContext,
        lut_cache: &LutPreparationCache,
    ) -> Result<Self, EffectGraphBuildError> {
        Self::prepare_hierarchical_with_resources(
            effects,
            masks,
            grade_before,
            grade_after,
            working_color_space,
            Some(frame_context),
            EffectPreparationContext::new(lut_cache),
            false,
        )
    }

    /// Prepare the hierarchy through immutable caller-owned resources. Image
    /// input selections belong only to the Clip stack; shared grades keep their
    /// separately prepared resources and author scopes.
    pub fn prepare_hierarchical_with_resources(
        effects: &[EffectNode],
        masks: &[MaskComponent],
        grade_before: &[PreparedGradeGraph],
        grade_after: &[PreparedGradeGraph],
        working_color_space: WorkingColorSpace,
        frame_context: Option<EffectFrameContext>,
        resources: EffectPreparationContext<'_>,
        auxiliary_preview: bool,
    ) -> Result<Self, EffectGraphBuildError> {
        if grade_before
            .iter()
            .chain(grade_after)
            .any(|grade| grade.inner.stack.auxiliary_preview != auxiliary_preview)
        {
            return Err(EffectGraphBuildError::InvalidGraph);
        }
        let stack = PreparedEffectStack::prepare_with_optional_frame_context(
            effects,
            working_color_space,
            frame_context,
            resources,
            masks,
            auxiliary_preview,
        )?;
        let masks = masks
            .iter()
            .filter(|mask| mask.applies_clip_coverage())
            .cloned()
            .collect::<Vec<_>>();
        let grade_before: Arc<[PreparedGradeGraph]> = grade_before.to_vec().into();
        let grade_after: Arc<[PreparedGradeGraph]> = grade_after.to_vec().into();
        let zero_evaluation = evaluate_effect_pipeline(
            &grade_before,
            &stack,
            &masks,
            &grade_after,
            zero_evaluation_time(frame_context),
            &[],
        );
        let zero_evaluation = zero_evaluation?;
        let zero_graph = zero_evaluation.graph;
        let mut zero_stage_bindings = zero_evaluation.stage_bindings;
        let proof = Arc::new(());
        for binding in Arc::make_mut(&mut zero_stage_bindings) {
            binding.seal_origin(&proof);
        }
        let execution_envelope = execution_envelope_for_bindings(&zero_stage_bindings)?;
        if zero_graph.is_identity() {
            let topology = Arc::new(
                prepare_effect_graph_topology(&zero_graph)
                    .ok_or(EffectGraphBuildError::InvalidGraph)?,
            );
            let zero_compiled = if execution_envelope.stages().is_empty() {
                identity_compiled_effect_graph().ok_or(EffectGraphBuildError::InvalidGraph)?
            } else {
                topology
                    .bind_with_execution_bindings(
                        zero_graph,
                        execution_envelope.clone(),
                        zero_stage_bindings,
                    )
                    .ok_or(EffectGraphBuildError::InvalidGraph)?
            };
            let dependency_identity =
                hierarchical_dependency_identity(&stack, &grade_before, &grade_after);
            return Ok(Self {
                inner: Arc::new(PreparedEffectProgramInner {
                    stack,
                    masks: masks.into(),
                    grade_before,
                    grade_after,
                    execution_envelope,
                    dependency_identity,
                    zero_topology: topology,
                    zero_compiled,
                    auxiliary_unavailable: Arc::from([]),
                    origin_family: Arc::new(()),
                }),
            });
        }

        let topology = Arc::new(
            prepare_effect_graph_topology(&zero_graph)
                .ok_or(EffectGraphBuildError::InvalidGraph)?,
        );
        let zero_compiled = topology
            .bind_with_execution_bindings(
                zero_graph,
                execution_envelope.clone(),
                zero_stage_bindings,
            )
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        let dependency_identity =
            hierarchical_dependency_identity(&stack, &grade_before, &grade_after);
        Ok(Self {
            inner: Arc::new(PreparedEffectProgramInner {
                stack,
                masks: masks.into(),
                grade_before,
                grade_after,
                execution_envelope,
                dependency_identity,
                zero_topology: topology,
                zero_compiled,
                auxiliary_unavailable: Arc::from([]),
                origin_family: Arc::new(()),
            }),
        })
    }

    /// Bind current animated values through the immutable zero-time topology
    /// or an uncached reference compilation.
    ///
    /// Production owners should use [`Self::evaluate_with_session`] so valid
    /// dynamic topology variants can reuse owner-scoped bounded residency.
    pub fn evaluate(
        &self,
        time: TimelineTime,
    ) -> Result<Arc<CompiledEffectGraph>, EffectGraphBuildError> {
        if time == zero_evaluation_time(self.inner.stack.frame_context) {
            return Ok(Arc::clone(&self.inner.zero_compiled));
        }
        let mut evaluation = evaluate_effect_pipeline(
            &self.inner.grade_before,
            &self.inner.stack,
            &self.inner.masks,
            &self.inner.grade_after,
            time,
            &self.inner.auxiliary_unavailable,
        )?;
        self.canonicalize_origins(&mut evaluation)?;
        let envelope = self.evaluation_envelope(&evaluation.stage_bindings)?;
        let graph = evaluation.graph;
        if graph.is_identity() && envelope.stages().is_empty() {
            return identity_compiled_effect_graph().ok_or(EffectGraphBuildError::InvalidGraph);
        }
        let topology = if self.inner.zero_topology.matches(&graph) {
            Arc::clone(&self.inner.zero_topology)
        } else {
            Arc::new(
                prepare_effect_graph_topology(&graph).ok_or(EffectGraphBuildError::InvalidGraph)?,
            )
        };
        topology
            .bind_with_execution_bindings(graph, envelope, evaluation.stage_bindings)
            .ok_or(EffectGraphBuildError::InvalidGraph)
    }

    /// Bind current animated values with dynamic-topology reuse owned by one
    /// Preview or Export Effect execution Session.
    ///
    /// The Prepared Program remains immutable. A topology that exceeds the
    /// Session's entry or byte grant is still used for this evaluation but is
    /// not retained for a later call.
    pub fn evaluate_with_session(
        &self,
        time: TimelineTime,
        session: &mut EffectExecutionSession,
    ) -> Result<Arc<CompiledEffectGraph>, EffectGraphBuildError> {
        if time == zero_evaluation_time(self.inner.stack.frame_context) {
            return Ok(Arc::clone(&self.inner.zero_compiled));
        }
        let mut evaluation = evaluate_effect_pipeline(
            &self.inner.grade_before,
            &self.inner.stack,
            &self.inner.masks,
            &self.inner.grade_after,
            time,
            &self.inner.auxiliary_unavailable,
        )?;
        self.canonicalize_origins(&mut evaluation)?;
        let envelope = self.evaluation_envelope(&evaluation.stage_bindings)?;
        let graph = evaluation.graph;
        if graph.is_identity() && envelope.stages().is_empty() {
            return identity_compiled_effect_graph().ok_or(EffectGraphBuildError::InvalidGraph);
        }
        let (topology, retain_after_binding) = if self.inner.zero_topology.matches(&graph) {
            (Arc::clone(&self.inner.zero_topology), false)
        } else if let Some(topology) = session.get_effect_topology(&graph) {
            (topology, false)
        } else {
            (
                Arc::new(
                    prepare_effect_graph_topology(&graph)
                        .ok_or(EffectGraphBuildError::InvalidGraph)?,
                ),
                true,
            )
        };
        let compiled = topology
            .bind_with_execution_bindings(graph, envelope, evaluation.stage_bindings)
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        if retain_after_binding {
            session.retain_effect_topology(topology);
        }
        Ok(compiled)
    }

    fn evaluation_envelope(
        &self,
        bindings: &[CompiledEffectStageBinding],
    ) -> Result<EffectExecutionEnvelope, EffectGraphBuildError> {
        // Topology can stay fixed while a sampled radius changes the ROI.
        // Reuse the prepared envelope only when the validated frame contracts
        // still match it, including stages that emitted no operation.
        let prepared = &self.inner.execution_envelope;
        if bindings
            .iter()
            .map(CompiledEffectStageBinding::contract)
            .eq(prepared.stages().iter().copied())
        {
            Ok(prepared.clone())
        } else {
            execution_envelope_for_bindings(bindings)
        }
    }

    /// Re-evaluate this exact frozen Preview program with host-proved missing
    /// addresses. The author snapshot and all unfailed Definition stages remain
    /// intact. Strict programs refuse this API, including an empty decision set.
    pub fn evaluate_auxiliary_preview(
        &self,
        time: TimelineTime,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<Arc<CompiledEffectGraph>, EffectGraphBuildError> {
        self.with_auxiliary_preview_unavailable_sources(unavailable)?.evaluate(time)
    }

    /// Freeze host-proved unavailable addresses into a read-only, attempt-local
    /// Preview view. Retain this view for temporal samples and processor input
    /// capabilities; the original program and its cached topology stay intact.
    /// Source facts must authorize these decisions for every sample evaluated
    /// through this view. A failure at only one decode time is not such proof.
    pub fn with_auxiliary_preview_unavailable_sources(
        &self,
        unavailable: &[mondrian_core::VisualSourceReference],
    ) -> Result<Self, EffectGraphBuildError> {
        if !self.auxiliary_preview_enabled() {
            return Err(EffectGraphBuildError::InvalidGraph);
        }
        let mut entries = unavailable
            .iter()
            .map(|reference| {
                serde_json::to_vec(reference)
                    .map(|bytes| (bytes, *reference))
                    .map_err(|_| EffectGraphBuildError::InvalidGraph)
            })
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        entries.dedup_by(|a, b| a.0 == b.0);
        let sources = entries.iter().map(|entry| entry.1).collect::<Vec<_>>();
        if self.inner.auxiliary_unavailable.as_ref() == sources.as_slice() {
            return Ok(self.clone());
        }
        let mut evaluation = evaluate_effect_pipeline(
            &self.inner.grade_before,
            &self.inner.stack,
            &self.inner.masks,
            &self.inner.grade_after,
            zero_evaluation_time(self.inner.stack.frame_context),
            &sources,
        )?;
        // A changed source context changes Definition entering values. Seal a
        // fresh capability owner: neither the base program nor another view
        // can authorize an input prefix from this view's graph.
        let proof = Arc::new(());
        for binding in Arc::make_mut(&mut evaluation.stage_bindings) {
            binding.seal_origin(&proof);
        }
        let envelope = execution_envelope_for_bindings(&evaluation.stage_bindings)?;
        let topology = if self.inner.zero_topology.matches(&evaluation.graph) {
            Arc::clone(&self.inner.zero_topology)
        } else {
            Arc::new(
                prepare_effect_graph_topology(&evaluation.graph)
                    .ok_or(EffectGraphBuildError::InvalidGraph)?,
            )
        };
        let zero_compiled = topology
            .bind_with_execution_bindings(
                evaluation.graph,
                envelope.clone(),
                evaluation.stage_bindings,
            )
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        let mut inner = (*self.inner).clone();
        inner.dependency_identity =
            hierarchical_dependency_identity(&inner.stack, &inner.grade_before, &inner.grade_after);
        if !entries.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(b"mondrian.auxiliary-preview-source-view.v1");
            hasher.update(inner.dependency_identity.resource_fingerprint);
            for (bytes, _) in entries {
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(bytes);
            }
            inner.dependency_identity.resource_fingerprint = hasher.finalize().into();
        }
        inner.execution_envelope = envelope;
        inner.zero_topology = topology;
        inner.zero_compiled = zero_compiled;
        inner.auxiliary_unavailable = sources.into();
        Ok(Self { inner: Arc::new(inner) })
    }

    /// Aggregated execution contract for the effect stack and masks.
    pub fn execution_contract(&self) -> EffectExecutionContract {
        self.inner.execution_envelope.aggregate()
    }

    /// Exact sequence frame contract bound during preparation, if any.
    pub fn frame_context(&self) -> Option<EffectFrameContext> {
        self.inner.stack.frame_context
    }

    /// Ordered per-stage contracts and homogeneous-backend evidence.
    pub fn execution_envelope(&self) -> &EffectExecutionEnvelope {
        &self.inner.execution_envelope
    }

    /// Cache identity that must accompany the owning Sequence revision.
    pub fn dependency_identity(&self) -> EffectProgramDependencyIdentity {
        self.inner.dependency_identity
    }

    /// Whether cross-revision reuse requires an explicit external-dependency
    /// observation.
    pub fn has_external_dependencies(&self) -> bool {
        self.inner.stack.has_external_dependencies()
            || self
                .inner
                .grade_before
                .iter()
                .chain(self.inner.grade_after.iter())
                .any(PreparedGradeGraph::has_external_dependencies)
    }

    /// Conservative logical bytes retained by this Prepared Program.
    ///
    /// The charge includes author snapshots, bound definitions/evaluators and
    /// their declared immutable resources, masks, execution evidence, the
    /// immutable zero-time topology, and its compiled graph. Dynamic topology
    /// variants belong to an `EffectExecutionSession` and cannot change this
    /// charge. Shared `Arc` payloads may be charged more than once so one cache
    /// owner never relies on another owner's residency. This is not allocator,
    /// RSS, or GPU-memory evidence.
    pub fn retained_bytes_estimate(&self) -> usize {
        let masks = self
            .inner
            .masks
            .iter()
            .map(|mask| {
                serde_json::to_vec(mask).map_or(
                    std::mem::size_of::<MaskComponent>().saturating_add(1024),
                    |bytes| bytes.len().max(1024),
                )
            })
            .fold(0_usize, usize::saturating_add);
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of::<PreparedEffectProgramInner>())
            .saturating_add(self.inner.stack.retained_bytes_estimate())
            .saturating_add(
                self.inner
                    .auxiliary_unavailable
                    .len()
                    .saturating_mul(std::mem::size_of::<mondrian_core::VisualSourceReference>()),
            )
            .saturating_add(2 * std::mem::size_of::<usize>())
            .saturating_add(
                self.inner
                    .grade_before
                    .iter()
                    .chain(self.inner.grade_after.iter())
                    .map(PreparedGradeGraph::retained_bytes_estimate)
                    .fold(0_usize, usize::saturating_add),
            )
            .saturating_add(
                self.inner.masks.len().saturating_mul(std::mem::size_of::<MaskComponent>()),
            )
            .saturating_add(masks)
            .saturating_add(
                self.inner
                    .execution_envelope
                    .stages()
                    .len()
                    .saturating_mul(std::mem::size_of::<EffectExecutionContract>()),
            )
            .saturating_add(self.inner.zero_topology.retained_bytes_estimate())
            .saturating_add(self.inner.zero_compiled.retained_bytes_estimate())
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(8))
    }

    /// Conservative charge for program handles retained by one owner.
    ///
    /// Every handle is charged, but clones of the same internal allocation
    /// retain its payload only once. Independently prepared programs remain
    /// separate charges even when their semantics match. Deduplication is
    /// local to this call; other owners must account for their own residency.
    pub fn retained_bytes_estimate_for_owner<'a>(
        programs: impl IntoIterator<Item = &'a Self>,
    ) -> usize {
        let mut allocations = HashSet::new();
        programs.into_iter().fold(0_usize, |retained, program| {
            let charge = if allocations.insert(Arc::as_ptr(&program.inner)) {
                program.retained_bytes_estimate()
            } else {
                std::mem::size_of::<Self>()
            };
            retained.saturating_add(charge)
        })
    }

    /// Revalidate process-local extension definitions and external resources.
    ///
    /// This is an explicit low-frequency cache-admission/invalidation check. It
    /// may read and parse external files and must never run in per-frame
    /// evaluation or frame-cache lookup.
    ///
    /// Extension-managed resources remain current only while their definition
    /// registry revision is unchanged; extensions must re-register when the
    /// identity they supplied during preparation changes.
    pub fn dependencies_are_current(&self) -> Result<bool, EffectDependencyCheckError> {
        if !dependencies_are_current_for_stack(&self.inner.stack)? {
            return Ok(false);
        }
        for grade in self.inner.grade_before.iter().chain(self.inner.grade_after.iter()) {
            if !grade.dependencies_are_current()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn root_resources_are_current(&self) -> Result<bool, EffectDependencyCheckError> {
        resources_are_current_for_stack(&self.inner.stack)
    }

    /// Cheap process-local definition/extension revision check.
    ///
    /// This does not read external resources and can reject a cached program
    /// before scheduling low-frequency dependency revalidation.
    pub fn definition_revision_is_current(&self) -> bool {
        effect_registry_revision() == self.inner.dependency_identity.definition_registry_revision
    }
}

/// Failure while revalidating a prepared program dependency.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectDependencyCheckError {
    /// A previously prepared external resource can no longer be read.
    #[error("cannot revalidate effect dependency `{path}`: {reason}")]
    Unreadable {
        /// Dependency path.
        path: PathBuf,
        /// Structured adapter error rendered for diagnostics.
        reason: String,
    },
    /// A frozen Custom OCIO configuration or LUT dependency changed.
    #[error("cannot revalidate the pinned OCIO effect dependency: {reason}")]
    ProjectOcio {
        /// Structured OCIO diagnostic.
        reason: String,
    },
}

fn dependency_identity(stack: &PreparedEffectStack) -> EffectProgramDependencyIdentity {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.prepared-effect-dependencies.v1");
    if stack.auxiliary_preview {
        hasher.update(b"auxiliary-preview-policy.v1");
    }
    hasher.update(stack.definition_registry_revision().to_le_bytes());
    for input in stack.image_inputs().iter() {
        hasher.update([2]);
        hasher.update(input.effect_id().to_string().as_bytes());
        hasher.update(input.provider_revision().to_le_bytes());
        hasher.update([match input.clock() {
            crate::EffectProcessorInputClock::Clip => 0,
            crate::EffectProcessorInputClock::Sequence => 1,
        }]);
        hasher.update((input.ports().len() as u64).to_le_bytes());
        for port in input.ports() {
            hasher.update((port.name.len() as u64).to_le_bytes());
            hasher.update(port.name.as_bytes());
            match port.nominal_range {
                crate::EffectImageInputNominalRange::Unbounded => hasher.update([0]),
                crate::EffectImageInputNominalRange::Finite(range) => {
                    hasher.update([1]);
                    for time in [range.start, range.duration] {
                        hasher.update(time.numerator().to_le_bytes());
                        hasher.update(time.denominator().to_le_bytes());
                    }
                }
            }
        }
    }
    for dependency in stack.dependencies() {
        match dependency {
            EffectResourceDependency::CubeLut { path, semantic_fingerprint } => {
                hasher.update([0]);
                let path = path.to_string_lossy();
                hasher.update((path.len() as u64).to_le_bytes());
                hasher.update(path.as_bytes());
                hasher.update(semantic_fingerprint);
            }
            EffectResourceDependency::ExtensionManaged { identity } => {
                hasher.update([1]);
                hasher.update((identity.len() as u64).to_le_bytes());
                hasher.update(identity.as_bytes());
            }
            EffectResourceDependency::ProjectOcio { semantic_fingerprint, .. } => {
                hasher.update([2]);
                hasher.update(semantic_fingerprint);
            }
            EffectResourceDependency::IccProfile { path, fingerprint } => {
                hasher.update([3]);
                let bytes = path.as_os_str().as_encoded_bytes();
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(bytes);
                hasher.update(fingerprint.as_bytes());
            }
        }
    }
    EffectProgramDependencyIdentity {
        definition_registry_revision: stack.definition_registry_revision(),
        resource_fingerprint: hasher.finalize().into(),
    }
}

fn hierarchical_dependency_identity(
    stack: &PreparedEffectStack,
    before: &[PreparedGradeGraph],
    after: &[PreparedGradeGraph],
) -> EffectProgramDependencyIdentity {
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.hierarchical-effect-dependencies.v1");
    let legacy = dependency_identity(stack);
    hasher.update(legacy.resource_fingerprint);
    for grade in before.iter().chain(after) {
        hasher.update(grade.dependency_identity().resource_fingerprint);
    }
    EffectProgramDependencyIdentity {
        definition_registry_revision: stack.definition_registry_revision(),
        resource_fingerprint: hasher.finalize().into(),
    }
}

fn evaluate_effect_pipeline(
    before: &[PreparedGradeGraph],
    stack: &PreparedEffectStack,
    masks: &[MaskComponent],
    after: &[PreparedGradeGraph],
    time: TimelineTime,
    unavailable: &[mondrian_core::VisualSourceReference],
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    let mut combined = EvaluatedEffectGraph {
        graph: EffectRenderGraph::identity(),
        stage_bindings: Arc::from([]),
    };
    for (index, grade) in before.iter().enumerate() {
        let evaluation = grade.evaluate_with_stage_bindings_and_sources(time, unavailable)?;
        append_evaluated_graph(
            &mut combined,
            evaluation,
            Some(ProgramGradePlacement::Before(index)),
        )?;
    }
    append_evaluated_graph(
        &mut combined,
        inject_masks(
            stack.evaluate_with_stage_bindings_and_sources(time, unavailable)?,
            masks,
            time,
        ),
        None,
    )?;
    for (index, grade) in after.iter().enumerate() {
        let evaluation = grade.evaluate_with_stage_bindings_and_sources(time, unavailable)?;
        append_evaluated_graph(
            &mut combined,
            evaluation,
            Some(ProgramGradePlacement::After(index)),
        )?;
    }
    Ok(combined)
}

#[derive(Clone, Copy)]
enum ProgramGradePlacement {
    Before(usize),
    After(usize),
}

fn evaluate_grade_input(
    grade: &PreparedGradeGraph,
    node: GradeGraphNodeId,
    time: TimelineTime,
    unavailable: &[mondrian_core::VisualSourceReference],
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    let Some(mondrian_core::GradeGraphNode {
        kind: GradeGraphNodeKind::Effect { input, .. }, ..
    }) = grade.inner.author_graph.nodes.iter().find(|candidate| candidate.id == node)
    else {
        return Err(EffectGraphBuildError::InvalidGraph);
    };
    evaluate_grade_graph_output(
        &grade.inner.author_graph,
        *input,
        &grade.inner.stack,
        &grade.inner.effect_instances,
        grade.inner.stack.working_color_space,
        time,
        unavailable,
    )
}

fn evaluate_input_pipeline(
    program: &PreparedEffectProgramInner,
    origin: EffectStageOrigin,
    time: TimelineTime,
) -> Result<EvaluatedEffectGraph, EffectGraphBuildError> {
    let mut combined = EvaluatedEffectGraph {
        graph: EffectRenderGraph::identity(),
        stage_bindings: Arc::from([]),
    };
    let before_count = match origin {
        EffectStageOrigin::BeforeGrade { assignment, .. } => assignment,
        _ => program.grade_before.len(),
    };
    for (index, grade) in program.grade_before.iter().take(before_count).enumerate() {
        append_evaluated_graph(
            &mut combined,
            grade.evaluate_with_stage_bindings_and_sources(time, &program.auxiliary_unavailable)?,
            Some(ProgramGradePlacement::Before(index)),
        )?;
    }
    if let EffectStageOrigin::BeforeGrade { assignment, node } = origin {
        let grade = program
            .grade_before
            .get(assignment)
            .ok_or(EffectGraphBuildError::InvalidGraph)?;
        append_evaluated_graph(
            &mut combined,
            evaluate_grade_input(grade, node, time, &program.auxiliary_unavailable)?,
            Some(ProgramGradePlacement::Before(assignment)),
        )?;
        return Ok(combined);
    }
    let stack_count = match origin {
        EffectStageOrigin::Stack { index } => index,
        EffectStageOrigin::AfterGrade { .. } => program.stack.instances.len(),
        _ => return Err(EffectGraphBuildError::InvalidGraph),
    };
    let instances = program
        .stack
        .instances
        .get(..stack_count)
        .ok_or(EffectGraphBuildError::InvalidGraph)?;
    let stack = evaluate_instances(
        instances,
        program.stack.working_color_space,
        program.stack.frame_context,
        time,
        &program.stack.masks,
        &AuxiliaryEvaluation {
            preview: program.stack.auxiliary_preview,
            unavailable: Arc::clone(&program.auxiliary_unavailable),
        },
    )?;
    let stack = if matches!(origin, EffectStageOrigin::AfterGrade { .. }) {
        inject_masks(stack, &program.masks, time)
    } else {
        stack
    };
    append_evaluated_graph(&mut combined, stack, None)?;
    if let EffectStageOrigin::AfterGrade { assignment, node } = origin {
        for (index, grade) in program.grade_after.iter().take(assignment).enumerate() {
            append_evaluated_graph(
                &mut combined,
                grade.evaluate_with_stage_bindings_and_sources(
                    time,
                    &program.auxiliary_unavailable,
                )?,
                Some(ProgramGradePlacement::After(index)),
            )?;
        }
        let grade =
            program.grade_after.get(assignment).ok_or(EffectGraphBuildError::InvalidGraph)?;
        append_evaluated_graph(
            &mut combined,
            evaluate_grade_input(grade, node, time, &program.auxiliary_unavailable)?,
            Some(ProgramGradePlacement::After(assignment)),
        )?;
    }
    Ok(combined)
}

fn append_evaluated_graph(
    combined: &mut EvaluatedEffectGraph,
    evaluation: EvaluatedEffectGraph,
    grade: Option<ProgramGradePlacement>,
) -> Result<(), EffectGraphBuildError> {
    let current = combined.graph.output.unwrap_or(EffectGraphNodeId(0));
    let mut ids = HashMap::with_capacity(evaluation.graph.nodes.len());
    ids.insert(EffectGraphNodeId(0), current);
    // Independent stacks/grades can both start at slot zero. Preserve explicit
    // slots when free; remap collisions and their source evidence together.
    let mut used_slots = combined
        .graph
        .nodes
        .iter()
        .filter_map(|node| match node.kind {
            EffectGraphNodeKind::ExternalInput { slot, .. } => Some(slot),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut slots = HashMap::new();
    let mut next_slot = 0u32;
    for node in &evaluation.graph.nodes {
        if let EffectGraphNodeKind::ExternalInput { slot, .. } = node.kind {
            if slot == crate::UNBOUND_AUXILIARY_SLOT || slots.contains_key(&slot) {
                return Err(EffectGraphBuildError::InvalidGraph);
            }
            let assigned = if !used_slots.contains(&slot) {
                slot
            } else {
                while used_slots.contains(&next_slot) {
                    next_slot =
                        next_slot.checked_add(1).ok_or(EffectGraphBuildError::InvalidGraph)?;
                }
                if next_slot == crate::UNBOUND_AUXILIARY_SLOT {
                    return Err(EffectGraphBuildError::InvalidGraph);
                }
                next_slot
            };
            slots.insert(slot, assigned);
            used_slots.insert(assigned);
        }
    }
    let mut next_id = u32::try_from(combined.graph.nodes.len())
        .map_err(|_| EffectGraphBuildError::InvalidGraph)?;
    for node in evaluation.graph.nodes.iter().skip(1) {
        let id = EffectGraphNodeId(next_id);
        next_id = next_id.checked_add(1).ok_or(EffectGraphBuildError::InvalidGraph)?;
        ids.insert(node.id, id);
        combined.graph.nodes.push(EffectGraphNode {
            id,
            kind: remap_graph_node_kind(&node.kind, &ids, &slots)?,
        });
    }
    combined.graph.output = Some(remap_graph_id(
        evaluation.graph.output.unwrap_or(EffectGraphNodeId(0)),
        &ids,
    )?);
    let mut bindings = combined.stage_bindings.to_vec();
    for binding in evaluation.stage_bindings.iter() {
        let mut remapped = CompiledEffectStageBinding::new(
            bindings.len(),
            binding.contract(),
            remap_graph_id(binding.input_value(), &ids)?,
            remap_graph_id(binding.output_value(), &ids)?,
            binding
                .emitted_nodes()
                .iter()
                .map(|id| remap_graph_id(*id, &ids))
                .collect::<Result<Vec<_>, _>>()?,
        )
        .with_auxiliary_sources(
            binding
                .auxiliary_sources()
                .iter()
                .map(|source| {
                    let slot = slots
                        .get(&source.slot())
                        .copied()
                        .ok_or(EffectGraphBuildError::InvalidGraph)?;
                    Ok(source.remapped(remap_graph_id(source.producer(), &ids)?, slot))
                })
                .collect::<Result<Vec<_>, EffectGraphBuildError>>()?
                .into(),
        )
        .with_input_history(
            binding
                .input_history()
                .iter()
                .map(|source| {
                    let slot = slots
                        .get(&source.slot())
                        .copied()
                        .ok_or(EffectGraphBuildError::InvalidGraph)?;
                    Ok(source.remapped(remap_graph_id(source.producer(), &ids)?, slot))
                })
                .collect::<Result<Vec<_>, EffectGraphBuildError>>()?
                .into(),
        )
        .with_auxiliary_preview_fallback(binding.auxiliary_preview_fallback().cloned())
        .with_native_mask_pipeline(binding.native_mask_pipeline())
        .with_explicit_primary_history(binding.primary_history_is_explicit())
        .with_origin(match (grade, binding.origin()) {
            (
                Some(ProgramGradePlacement::Before(assignment)),
                Some(EffectStageOrigin::GradeLocal { node }),
            ) => Some(EffectStageOrigin::BeforeGrade { assignment, node }),
            (
                Some(ProgramGradePlacement::After(assignment)),
                Some(EffectStageOrigin::GradeLocal { node }),
            ) => Some(EffectStageOrigin::AfterGrade { assignment, node }),
            (None, origin) => origin,
            _ => None,
        });
        remapped.sequential_sample = binding.sequential_sample.clone();
        bindings.push(remapped);
    }
    combined.stage_bindings = bindings.into();
    Ok(())
}

fn remap_graph_node_kind(
    kind: &EffectGraphNodeKind,
    ids: &HashMap<EffectGraphNodeId, EffectGraphNodeId>,
    slots: &HashMap<u32, u32>,
) -> Result<EffectGraphNodeKind, EffectGraphBuildError> {
    let remap = |id| remap_graph_id(id, ids);
    Ok(match kind {
        EffectGraphNodeKind::Source => return Err(EffectGraphBuildError::InvalidGraph),
        EffectGraphNodeKind::CustomSource { op, domain_contract } => {
            EffectGraphNodeKind::CustomSource { op: op.clone(), domain_contract: *domain_contract }
        }
        EffectGraphNodeKind::UnaryEffect { input, op } => {
            EffectGraphNodeKind::UnaryEffect { input: remap(*input)?, op: op.clone() }
        }
        EffectGraphNodeKind::DomainEffect { input, op, domain_contract } => {
            EffectGraphNodeKind::DomainEffect {
                input: remap(*input)?,
                op: op.clone(),
                domain_contract: *domain_contract,
            }
        }
        EffectGraphNodeKind::Blend { base, overlay, blend_mode, opacity } => {
            EffectGraphNodeKind::Blend {
                base: remap(*base)?,
                overlay: remap(*overlay)?,
                blend_mode: *blend_mode,
                opacity: *opacity,
            }
        }
        EffectGraphNodeKind::Mask { input, mask, invert, mask_op } => EffectGraphNodeKind::Mask {
            input: remap(*input)?,
            mask: remap(*mask)?,
            invert: *invert,
            mask_op: *mask_op,
        },
        EffectGraphNodeKind::MaskSource { shape, feather, expansion, opacity, invert } => {
            EffectGraphNodeKind::MaskSource {
                shape: shape.clone(),
                feather: *feather,
                expansion: *expansion,
                opacity: *opacity,
                invert: *invert,
            }
        }
        EffectGraphNodeKind::MaskCombine { left, right, mask_op } => {
            EffectGraphNodeKind::MaskCombine {
                left: remap(*left)?,
                right: remap(*right)?,
                mask_op: *mask_op,
            }
        }
        EffectGraphNodeKind::MatteMix { base, graded, matte, amount } => {
            EffectGraphNodeKind::MatteMix {
                base: remap(*base)?,
                graded: remap(*graded)?,
                matte: remap(*matte)?,
                amount: *amount,
            }
        }
        EffectGraphNodeKind::PreviewWindow { original, processed, window } => {
            EffectGraphNodeKind::PreviewWindow {
                original: remap(*original)?,
                processed: remap(*processed)?,
                window: *window,
            }
        }
        EffectGraphNodeKind::GrainSampleBoxes { input, placement } => {
            EffectGraphNodeKind::GrainSampleBoxes {
                input: remap(*input)?,
                placement: placement.clone(),
            }
        }
        EffectGraphNodeKind::ExternalInput { slot, format, alpha, domain, time_offset } => {
            EffectGraphNodeKind::ExternalInput {
                slot: slots.get(slot).copied().ok_or(EffectGraphBuildError::InvalidGraph)?,
                format: *format,
                alpha: *alpha,
                domain: *domain,
                time_offset: *time_offset,
            }
        }
        EffectGraphNodeKind::AuxiliaryEffect {
            input,
            auxiliary,
            op,
            role,
            sampling,
            output_matte,
        } => EffectGraphNodeKind::AuxiliaryEffect {
            input: remap(*input)?,
            auxiliary: remap(*auxiliary)?,
            op: op.clone(),
            role: *role,
            sampling: *sampling,
            output_matte: *output_matte,
        },
        EffectGraphNodeKind::MultiSource { input, sources, effect } => {
            EffectGraphNodeKind::MultiSource {
                input: remap(*input)?,
                sources: crate::multi_source::resolve_sources(sources, remap)?.into(),
                effect: effect.clone(),
            }
        }
        EffectGraphNodeKind::MultiInput { inputs, blend_mode, opacity } => {
            EffectGraphNodeKind::MultiInput {
                inputs: inputs.iter().map(|id| remap(*id)).collect::<Result<Vec<_>, _>>()?,
                blend_mode: *blend_mode,
                opacity: *opacity,
            }
        }
    })
}

fn remap_graph_id(
    id: EffectGraphNodeId,
    ids: &HashMap<EffectGraphNodeId, EffectGraphNodeId>,
) -> Result<EffectGraphNodeId, EffectGraphBuildError> {
    ids.get(&id).copied().ok_or(EffectGraphBuildError::InvalidGraph)
}

fn dependencies_are_current_for_stack(
    stack: &PreparedEffectStack,
) -> Result<bool, EffectDependencyCheckError> {
    if effect_registry_revision() != stack.definition_registry_revision() {
        return Ok(false);
    }
    resources_are_current_for_stack(stack)
}

fn resources_are_current_for_stack(
    stack: &PreparedEffectStack,
) -> Result<bool, EffectDependencyCheckError> {
    for dependency in stack.dependencies() {
        match dependency {
            EffectResourceDependency::CubeLut { path, semantic_fingerprint } => {
                let current = crate::Lut3D::from_cube_file(path).map_err(|error| {
                    EffectDependencyCheckError::Unreadable {
                        path: path.clone(),
                        reason: error.to_string(),
                    }
                })?;
                if PreparedLut3D::new(current).semantic_fingerprint() != semantic_fingerprint {
                    return Ok(false);
                }
            }
            EffectResourceDependency::ExtensionManaged { .. } => {}
            EffectResourceDependency::IccProfile { path, fingerprint } => {
                use mondrian_core::{
                    display_calibration::IccProfileFingerprint,
                    icc_rgb_transform::read_rgb_profile_file,
                };
                let bytes = read_rgb_profile_file(path).map_err(|error| {
                    EffectDependencyCheckError::Unreadable {
                        path: path.clone(),
                        reason: error.to_string(),
                    }
                })?;
                if IccProfileFingerprint::from_bytes(&bytes) != *fingerprint {
                    return Ok(false);
                }
            }
            EffectResourceDependency::ProjectOcio { engine, .. } => {
                engine
                    .ensure_loaded()
                    .map_err(|reason| EffectDependencyCheckError::ProjectOcio { reason })?;
            }
        }
    }
    Ok(true)
}

fn inject_masks(
    mut evaluation: EvaluatedEffectGraph,
    masks: &[MaskComponent],
    time: TimelineTime,
) -> EvaluatedEffectGraph {
    let graph = &mut evaluation.graph;
    let base = EffectGraphNodeId(0);
    let graded = graph.output.unwrap_or(base);
    let stage_input = graded;
    let mut emitted_nodes = Vec::with_capacity(masks.len().saturating_mul(2));
    let mut matte = None;
    let mut next_id = graph.nodes.len() as u32;
    for mask in masks {
        let params = mask.evaluate_at(time);
        let source_id = EffectGraphNodeId(next_id);
        next_id += 1;
        graph.nodes.push(EffectGraphNode {
            id: source_id,
            kind: EffectGraphNodeKind::MaskSource {
                shape: params.shape,
                feather: params.feather,
                expansion: params.expansion,
                opacity: params.opacity,
                invert: params.invert,
            },
        });
        emitted_nodes.push(source_id);
        matte = Some(match matte {
            None => source_id,
            Some(left) => {
                let combine_id = EffectGraphNodeId(next_id);
                next_id += 1;
                graph.nodes.push(EffectGraphNode {
                    id: combine_id,
                    kind: EffectGraphNodeKind::MaskCombine {
                        left,
                        right: source_id,
                        mask_op: params.mask_op.into(),
                    },
                });
                emitted_nodes.push(combine_id);
                combine_id
            }
        });
    }
    if let Some(matte) = matte {
        let mix_id = EffectGraphNodeId(next_id);
        graph.nodes.push(EffectGraphNode {
            id: mix_id,
            kind: EffectGraphNodeKind::MatteMix { base, graded, matte, amount: 1.0 },
        });
        emitted_nodes.push(mix_id);
        graph.output = Some(mix_id);
    }
    if !masks.is_empty() {
        let mut stage_bindings = evaluation.stage_bindings.to_vec();
        stage_bindings.push(CompiledEffectStageBinding::new(
            stage_bindings.len(),
            mask_execution_contract(),
            stage_input,
            graph.output.unwrap_or(stage_input),
            emitted_nodes,
        ));
        evaluation.stage_bindings = stage_bindings.into();
    }
    evaluation
}

fn mask_execution_contract() -> EffectExecutionContract {
    EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_U8
            .union(EffectExecutionModes::CPU_F32)
            .union(EffectExecutionModes::GPU_F32),
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::PixelLocal,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::GeneralDag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        register_effect_definition, EffectColorDomainContract, EffectDefinition,
        EffectGraphBuilder, EffectGraphPreparer, EffectNodeExt, EffectRenderOp, MaskEvaluation,
        MaskShape,
    };
    use mondrian_core::{
        automation::{Keyframe, ParameterResourceReference, PropertyValue},
        effect_data::EffectType,
        types::BlendMode,
    };
    use std::{
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    const IDENTITY_CUBE_2: &str = "LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
";

    fn tt(value: i64) -> TimelineTime {
        TimelineTime::new(value, 1).expect("test time")
    }

    fn temporary_cube(prefix: &str) -> PathBuf {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{unique}.cube"));
        std::fs::write(&path, IDENTITY_CUBE_2).expect("write cube");
        path
    }

    fn bound_lut_effect(path: &Path) -> EffectNode {
        let mut effect = EffectNode::with_defaults(EffectType::Lut3D);
        let processing_space_id = EffectType::Lut3D
            .parameter_id("processing_space")
            .expect("processing-space parameter ID");
        let path_id = EffectType::Lut3D.parameter_id("path").expect("path parameter ID");
        effect
            .set_static_value_by_parameter(
                &processing_space_id,
                PropertyValue::Enum("scene_linear".to_owned()),
            )
            .expect("bind processing space");
        effect
            .set_static_value_by_parameter(
                &path_id,
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: path.to_path_buf().into(),
                }),
            )
            .expect("bind LUT path");
        effect
    }

    fn prepared_lut_from_program(program: &PreparedEffectProgram) -> Arc<PreparedLut3D> {
        let compiled = program.evaluate(TimelineTime::ZERO).expect("evaluate prepared LUT program");
        compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::UnaryEffect {
                    op: EffectRenderOp::Lut3D { lut, .. }, ..
                }
                | EffectGraphNodeKind::DomainEffect {
                    op: EffectRenderOp::Lut3D { lut, .. }, ..
                } => Some(Arc::clone(lut)),
                _ => None,
            })
            .expect("prepared LUT operation")
    }

    fn integrated_input(path: &Path, space: &str) -> EffectNode {
        let kind = EffectType::IntegratedColor;
        let mut effect = EffectNode::with_defaults(kind.clone());
        for (key, value) in [
            (
                "input_lut",
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: path.to_path_buf().into(),
                }),
            ),
            ("input_lut_space", PropertyValue::Enum(space.into())),
            ("exposure", PropertyValue::Float(1.0)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        effect
    }

    #[test]
    fn integrated_color_input_lut_reuses_frozen_cube_before_gpu_grade() {
        let path = temporary_cube("integrated-input");
        let cache = LutPreparationCache::new(crate::LutPreparationCacheConfig::new(4, 1024 * 1024));
        let ws = WorkingColorSpace::LinearRec709;
        let prepare = |effect| {
            PreparedEffectProgram::prepare_with_lut_cache(&[effect], &[], ws, &cache).unwrap()
        };
        let identity = prepare(EffectNode::with_defaults(EffectType::IntegratedColor));
        assert!(!identity.has_external_dependencies());
        let standalone = prepare(bound_lut_effect(&path));
        let program = prepare(integrated_input(&path, "scene_linear"));
        let frozen = prepared_lut_from_program(&standalone);
        assert!(Arc::ptr_eq(&frozen, &prepared_lut_from_program(&program)));
        assert!(program.has_external_dependencies());
        assert!(program.dependencies_are_current().unwrap());
        let graph = program.evaluate(TimelineTime::ZERO).unwrap();
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [crate::EffectGpuStage::PointOps { operations, .. }, crate::EffectGpuStage::Spatial {
            pass: crate::EffectGpuSpatialPass::IntegratedColor { .. },
            ..
        }] = pipeline.stages()
        else {
            panic!("expected input LUT before the spatial grade")
        };
        assert!(matches!(
            operations.as_slice(),
            [crate::EffectGpuPointOp::Lut3D { lut, intensity, options, .. }]
                if Arc::ptr_eq(lut, &frozen)
                    && *intensity == 1.0 && *options == crate::Lut3DOptions::default()
        ));
        std::fs::write(&path, IDENTITY_CUBE_2.replace("1 1 1", "0 1 1")).unwrap();
        assert!(!program.dependencies_are_current().unwrap());
        std::fs::remove_file(&path).unwrap();
        cache.clear();
        assert!(program.dependencies_are_current().is_err());
        assert!(Arc::ptr_eq(&frozen, &prepared_lut_from_program(&program)));
        let missing =
            PreparedEffectProgram::prepare(&[integrated_input(&path, "scene_linear")], &[], ws);
        assert!(matches!(
            missing,
            Err(EffectGraphBuildError::ResourceUnavailable {
                recovery: crate::EffectResourceRecovery::ExternalChange, parameter_id, ..
            }) if parameter_id == EffectType::IntegratedColor.parameter_id("input_lut").unwrap()
        ));
    }

    #[test]
    fn integrated_color_input_lut_preserves_processing_domain_only_for_cube() {
        let path = temporary_cube("integrated-domain");
        let prepare = |space| {
            PreparedEffectProgram::prepare(
                &[integrated_input(&path, space)],
                &[],
                WorkingColorSpace::LinearRec709,
            )
        };
        assert!(matches!(
            prepare("unassigned"),
            Err(EffectGraphBuildError::ResourceUnavailable {
                recovery: crate::EffectResourceRecovery::AuthorEdit, parameter_id, ..
            }) if parameter_id == EffectType::IntegratedColor.parameter_id("input_lut_space").unwrap()
        ));
        let program = prepare("srgb").unwrap();
        std::fs::remove_file(&path).unwrap();
        let compiled = program.evaluate(TimelineTime::ZERO).unwrap();
        let nodes = &compiled.graph().nodes;
        let domain = crate::EffectColorDomain::DisplayEncodedRgb {
            color_space: mondrian_core::types::ColorSpace::Srgb,
        };
        let lut = nodes
            .iter()
            .position(|node| {
                matches!(
                    &node.kind,
                    EffectGraphNodeKind::DomainEffect {
                        op: EffectRenderOp::Lut3D { .. }, domain_contract, ..
                    } if *domain_contract == EffectColorDomainContract::preserving(domain)
                )
            })
            .unwrap();
        assert!(matches!(
            &nodes[lut + 1].kind,
            EffectGraphNodeKind::UnaryEffect { op: EffectRenderOp::IntegratedColor { .. }, .. }
        ));
    }

    fn cpu_linear_contract() -> EffectExecutionContract {
        EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::PixelLocal,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        }
    }

    fn dynamic_topology_program(key: &str) -> PreparedEffectProgram {
        let effect_type = EffectType::External(key.to_owned());
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Dynamic Topology",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(cpu_linear_contract())
            .with_graph_builder(Arc::new(|_, context, graph| {
                if context.time != TimelineTime::ZERO {
                    graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.75 });
                }
                Ok(())
            })),
        )
        .expect("register dynamic topology definition");
        PreparedEffectProgram::prepare(
            &[EffectNode::new(effect_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare dynamic topology program")
    }

    fn dynamic_temporal_topology_program(key: &str) -> PreparedEffectProgram {
        let dynamic_effect_type = EffectType::External(key.to_owned());
        let temporal_effect_type = EffectType::External(format!("{key}.temporal"));
        let offset = TimelineTime::new(1, 2).expect("temporal offset");
        register_effect_definition(
            EffectDefinition::new(
                dynamic_effect_type.key(),
                "Dynamic Temporal Topology",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(cpu_linear_contract())
            .with_graph_builder(Arc::new(|_, context, graph| {
                if context.time != TimelineTime::ZERO {
                    graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.75 });
                }
                Ok(())
            })),
        )
        .expect("register dynamic topology definition");
        register_effect_definition(
            EffectDefinition::new(
                temporal_effect_type.key(),
                "Temporal Topology Consumer",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                temporal_input: EffectTemporalInputExtent {
                    past: crate::EffectTemporalSpan::Finite(offset),
                    future: crate::EffectTemporalSpan::None,
                },
                ..cpu_linear_contract()
            })
            .with_graph_builder(Arc::new(move |_, _, graph| {
                graph.append_unary(EffectRenderOp::TemporalFrameBlend {
                    sample_offset: TimelineTime::ZERO.checked_sub(offset).expect("past offset"),
                    mix: 0.25,
                });
                Ok(())
            })),
        )
        .expect("register temporal topology definition");
        PreparedEffectProgram::prepare(
            &[
                EffectNode::new(dynamic_effect_type),
                EffectNode::new(temporal_effect_type),
            ],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare dynamic temporal topology program")
    }

    fn topology_session_config(
        max_cache_entries: usize,
        max_cache_bytes: usize,
    ) -> crate::EffectExecutionSessionConfig {
        crate::EffectExecutionSessionConfig {
            max_cache_entries,
            max_cache_bytes,
            max_working_bytes: 1024 * 1024,
            max_gpu_plan_entries: 0,
            max_gpu_plan_bytes: 0,
            max_processor_instances: 0,
            max_processor_bytes: 0,
        }
    }

    #[test]
    fn preparation_rejects_missing_definition() {
        let effect = EffectNode::new(EffectType::External("plugin.prepared.missing".to_owned()));
        assert!(matches!(
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709),
            Err(EffectGraphBuildError::DefinitionUnavailable { .. })
        ));
    }

    #[test]
    fn prepared_mask_contract_preserves_exact_partial_roi() {
        let mask = MaskComponent::new(
            "subject".to_owned(),
            MaskEvaluation {
                shape: MaskShape::Rectangle {
                    x: 0.2,
                    y: 0.25,
                    width: 0.5,
                    height: 0.4,
                    corner_radius: 0.05,
                },
                feather: 7.0,
                ..MaskEvaluation::default()
            },
        );
        let program = PreparedEffectProgram::prepare(&[], &[mask], WorkingColorSpace::LinearRec709)
            .expect("prepare Mask program");
        let graph = program.evaluate(tt(3)).expect("evaluate Mask graph");
        let output_roi = crate::EffectPixelRoi::new(17, 9, 23, 11);
        let demand = graph
            .plan_execution_demand(tt(3), crate::EffectFrameExtent::new(1920, 1080), output_roi)
            .expect("plan exact Mask demand");

        assert_eq!(
            graph.execution_envelope().aggregate().roi_propagation,
            EffectRoiPropagation::PixelLocal
        );
        assert_eq!(demand.input_roi().region(), output_roi);
    }

    fn exposure_effect(stops: f32) -> EffectNode {
        let mut effect = EffectNode::with_defaults(EffectType::BasicCorrection);
        let exposure_id = EffectType::BasicCorrection
            .parameter_id("master_exposure")
            .expect("exposure parameter ID");
        effect
            .set_static_value_by_parameter(&exposure_id, PropertyValue::Float(stops))
            .expect("set exposure");
        effect
    }

    fn serial_grade(effect: EffectNode) -> GradeGraph {
        let input = GradeGraphNodeId::new();
        let output = GradeGraphNodeId::new();
        GradeGraph {
            nodes: mondrian_core::AuthoringList::from([
                mondrian_core::GradeGraphNode { id: input, kind: GradeGraphNodeKind::Input },
                mondrian_core::GradeGraphNode {
                    id: output,
                    kind: GradeGraphNodeKind::Effect { input, effect },
                },
            ]),
            output,
        }
    }

    #[test]
    fn prepared_grade_lowers_parallel_and_layer_to_shared_execution_ir() {
        let input = GradeGraphNodeId::new();
        let left = GradeGraphNodeId::new();
        let right = GradeGraphNodeId::new();
        let parallel = GradeGraphNodeId::new();
        let output = GradeGraphNodeId::new();
        let graph = GradeGraph {
            nodes: mondrian_core::AuthoringList::from([
                mondrian_core::GradeGraphNode { id: input, kind: GradeGraphNodeKind::Input },
                mondrian_core::GradeGraphNode {
                    id: left,
                    kind: GradeGraphNodeKind::Effect { input, effect: exposure_effect(1.0) },
                },
                mondrian_core::GradeGraphNode {
                    id: right,
                    kind: GradeGraphNodeKind::Effect { input, effect: exposure_effect(-1.0) },
                },
                mondrian_core::GradeGraphNode {
                    id: parallel,
                    kind: GradeGraphNodeKind::Parallel {
                        inputs: mondrian_core::AuthoringList::from([left, right]),
                        blend_mode: BlendMode::Normal,
                        opacity: 0.75,
                    },
                },
                mondrian_core::GradeGraphNode {
                    id: output,
                    kind: GradeGraphNodeKind::Layer {
                        base: input,
                        overlay: parallel,
                        blend_mode: BlendMode::Normal,
                        opacity: 0.5,
                    },
                },
            ]),
            output,
        };
        let grade = PreparedGradeGraph::prepare(&graph, WorkingColorSpace::LinearRec709)
            .expect("prepare grade DAG");
        let program = PreparedEffectProgram::prepare_hierarchical_with_lut_cache(
            &[],
            &[],
            &[grade],
            &[],
            WorkingColorSpace::LinearRec709,
            &LutPreparationCache::uncached(),
        )
        .expect("prepare hierarchical program");
        let compiled = program.evaluate(TimelineTime::ZERO).expect("compile grade DAG");

        assert!(compiled
            .graph()
            .nodes
            .iter()
            .any(|node| matches!(&node.kind, EffectGraphNodeKind::MultiInput { .. })));
        assert!(compiled
            .graph()
            .nodes
            .iter()
            .any(|node| matches!(&node.kind, EffectGraphNodeKind::Blend { .. })));
        assert_eq!(compiled.stage_bindings().len(), 4);
    }

    #[test]
    fn hierarchical_program_orders_group_pre_clip_stack_and_clip_group_post() {
        let before = PreparedGradeGraph::prepare(
            &serial_grade(exposure_effect(1.0)),
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare before grade");
        let after = PreparedGradeGraph::prepare(
            &serial_grade(exposure_effect(-1.0)),
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare after grade");
        let program = PreparedEffectProgram::prepare_hierarchical_with_lut_cache(
            &[exposure_effect(0.5)],
            &[],
            &[before],
            &[after],
            WorkingColorSpace::LinearRec709,
            &LutPreparationCache::uncached(),
        )
        .expect("prepare hierarchy");
        let compiled = program.evaluate(TimelineTime::ZERO).expect("compile hierarchy");
        let bindings = compiled.stage_bindings();

        assert_eq!(bindings.len(), 3);
        assert_eq!(bindings[0].stage_index(), 0);
        assert_eq!(bindings[1].stage_index(), 1);
        assert_eq!(bindings[2].stage_index(), 2);
        assert_eq!(bindings[1].input_value(), bindings[0].output_value());
        assert_eq!(bindings[2].input_value(), bindings[1].output_value());
        assert_eq!(compiled.graph().output, Some(bindings[2].output_value()));
    }

    #[test]
    fn prepared_grade_clones_share_resources_and_animated_evaluation_changes_only_frame_graph() {
        let mut effect = EffectNode::with_defaults(EffectType::BasicCorrection);
        let exposure_id = EffectType::BasicCorrection
            .parameter_id("master_exposure")
            .expect("exposure parameter ID");
        let path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &exposure_id)
            .map(|(_, property)| property.descriptor.path.clone())
            .expect("exposure property");
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(0.0)))
            .expect("first key");
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(2.0)))
            .expect("second key");
        let prepared =
            PreparedGradeGraph::prepare(&serial_grade(effect), WorkingColorSpace::LinearRec709)
                .expect("prepare animated grade");
        let shared = prepared.clone();
        assert!(Arc::ptr_eq(&prepared.inner, &shared.inner));

        let program = PreparedEffectProgram::prepare_hierarchical_with_lut_cache(
            &[],
            &[],
            &[prepared],
            &[],
            WorkingColorSpace::LinearRec709,
            &LutPreparationCache::uncached(),
        )
        .expect("prepare animated hierarchy");
        let retained = program.retained_bytes_estimate();
        let early = program.evaluate(tt(2)).expect("early frame");
        let late = program.evaluate(tt(8)).expect("late frame");
        assert_ne!(early.signature_hash(), late.signature_hash());
        assert_eq!(program.retained_bytes_estimate(), retained);
    }

    #[test]
    fn prepared_grade_reports_stable_graph_identity_and_external_lut_dependency() {
        let missing_output = GradeGraphNodeId::new();
        let invalid = GradeGraph {
            nodes: mondrian_core::AuthoringList::from([mondrian_core::GradeGraphNode {
                id: GradeGraphNodeId::new(),
                kind: GradeGraphNodeKind::Input,
            }]),
            output: missing_output,
        };
        for _ in 0..2 {
            assert!(matches!(
                PreparedGradeGraph::prepare(&invalid, WorkingColorSpace::LinearRec709),
                Err(EffectGraphBuildError::GradeGraphInvalidAuthorState {
                    output_node_id,
                    ..
                }) if output_node_id == missing_output
            ));
        }

        let path = temporary_cube("mondrian-prepared-grade-lut");
        let grade = (0..32)
            .find_map(|_| {
                // Other unit tests register extensions in this process. A registry
                // edit legitimately invalidates a prepared graph; only assert
                // LUT freshness across a coherent registry observation.
                let revision = effect_registry_revision();
                let prepared = PreparedGradeGraph::prepare(
                    &serial_grade(bound_lut_effect(&path)),
                    WorkingColorSpace::LinearRec709,
                );
                let current = prepared.as_ref().map(|grade| grade.dependencies_are_current());
                if effect_registry_revision() != revision {
                    std::thread::yield_now();
                    return None;
                }
                assert!(current.expect("prepare grade LUT").expect("check grade LUT"));
                Some(prepared.expect("prepare grade LUT"))
            })
            .expect("effect registry must stabilize during LUT freshness check");
        assert!(grade.has_external_dependencies());
        assert!(grade.retained_bytes_estimate() > std::mem::size_of::<PreparedGradeGraph>());
        let _ = std::fs::remove_file(path);
    }

    fn execute_window(shape: MaskShape, invert: bool) -> Vec<[f32; 4]> {
        let mask = MaskComponent::new(
            "window".to_owned(),
            MaskEvaluation { shape, invert, ..MaskEvaluation::default() },
        );
        let graph = PreparedEffectProgram::prepare(
            &[exposure_effect(1.0)],
            &[mask],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare Power Window program")
        .evaluate(TimelineTime::ZERO)
        .expect("evaluate Power Window graph");
        let mask_binding = graph.stage_bindings().last().expect("Mask stage binding");
        let node_modes = mask_binding
            .emitted_nodes()
            .iter()
            .map(|node| graph.node_execution_modes(*node).expect("node execution modes"))
            .collect::<Vec<_>>();
        assert!(node_modes.iter().any(|modes| {
            modes.contains(
                crate::EffectProcessingBackend::Cpu,
                crate::EffectWorkingPrecision::NormalizedU8,
            )
        }));
        assert!(node_modes.iter().any(|modes| {
            modes.contains(
                crate::EffectProcessingBackend::Gpu,
                crate::EffectWorkingPrecision::Float32,
            )
        }));

        let input = vec![[1.5, -0.25, 0.125, 0.37]; 64];
        crate::apply_compiled_effect_graph_rgba_f32(
            crate::EffectFloatFrameView::new(
                crate::EffectFrameExtent::new(8, 8),
                crate::EffectValueFormat::new(
                    crate::EffectWorkingPrecision::Float32,
                    crate::EffectColorDomain::SceneLinearRgb,
                    mondrian_core::ColorFrameAlpha::StraightCoverage,
                ),
                mondrian_core::ImageSampling::UNIT_SQUARE,
                &input,
            ),
            &graph,
            0,
        )
        .expect("execute Power Window graph")
        .into_parts()
        .3
    }

    #[test]
    fn prepared_rectangle_ellipse_and_bezier_are_grade_mattes_not_alpha_masks() {
        let shapes = [
            MaskShape::Rectangle {
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
                corner_radius: 0.08,
            },
            MaskShape::Ellipse {
                center: glam::Vec2::splat(0.5),
                radii: glam::Vec2::splat(0.3),
            },
            MaskShape::Path {
                points: vec![
                    crate::BezierPoint::new(glam::Vec2::new(0.25, 0.25)),
                    crate::BezierPoint::new(glam::Vec2::new(0.75, 0.25)),
                    crate::BezierPoint::new(glam::Vec2::new(0.75, 0.75)),
                    crate::BezierPoint::new(glam::Vec2::new(0.25, 0.75)),
                ],
                closed: true,
            },
        ];

        for shape in shapes {
            let output = execute_window(shape, false);
            let outside = output[0];
            let inside = output[4 * 8 + 4];
            assert_eq!(outside, [1.5, -0.25, 0.125, 0.37]);
            assert_eq!(inside, [3.0, -0.5, 0.25, 0.37]);
            assert!(
                inside[0] > 1.0 && inside[1] < 0.0,
                "HDR/negative RGB must survive"
            );
        }
    }

    #[test]
    fn prepared_power_window_invert_reverses_grade_selection_without_touching_alpha() {
        let output = execute_window(
            MaskShape::Rectangle {
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
                corner_radius: 0.0,
            },
            true,
        );

        assert_eq!(output[0], [3.0, -0.5, 0.25, 0.37]);
        assert_eq!(output[4 * 8 + 4], [1.5, -0.25, 0.125, 0.37]);
        assert!(output.iter().all(|pixel| pixel[3] == 0.37));
    }

    #[test]
    fn conservative_extension_default_fails_closed() {
        let effect_type = EffectType::External("plugin.prepared.conservative".to_owned());
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Conservative",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_graph_builder(Arc::new(|_, _, _| Ok(()))),
        )
        .expect("register extension");
        let effect = EffectNode::new(effect_type);
        assert!(matches!(
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709),
            Err(EffectGraphBuildError::ExecutionContractUnavailable { .. })
        ));
    }

    #[test]
    fn explicit_lut_cache_shares_payload_and_program_charge_includes_table() {
        let path = temporary_cube("mondrian-prepared-explicit-lut-cache");
        let effect = bound_lut_effect(&path);
        let cache = LutPreparationCache::new(crate::LutPreparationCacheConfig::new(4, 1024 * 1024));

        let first = PreparedEffectProgram::prepare_with_lut_cache(
            std::slice::from_ref(&effect),
            &[],
            WorkingColorSpace::LinearRec709,
            &cache,
        )
        .expect("prepare first program");
        let second = PreparedEffectProgram::prepare_with_lut_cache(
            &[effect],
            &[],
            WorkingColorSpace::LinearRec709,
            &cache,
        )
        .expect("prepare second program");
        let first_lut = prepared_lut_from_program(&first);
        let second_lut = prepared_lut_from_program(&second);
        assert!(Arc::ptr_eq(&first_lut, &second_lut));

        let diagnostics = cache.diagnostics();
        assert_eq!(diagnostics.entries, 1);
        assert!(diagnostics.retained_bytes >= first_lut.retained_bytes_estimate());
        assert!(diagnostics.retained_bytes <= diagnostics.max_bytes);
        let identity = PreparedEffectProgram::prepare(&[], &[], WorkingColorSpace::LinearRec709)
            .expect("prepare identity");
        assert!(first.retained_bytes_estimate() > identity.retained_bytes_estimate());
        assert!(first.retained_bytes_estimate() >= first_lut.retained_bytes_estimate());

        cache.clear();
        assert!(cache.is_empty());
        let retained_after_eviction = prepared_lut_from_program(&first);
        assert!(
            Arc::ptr_eq(&retained_after_eviction, &first_lut),
            "cache eviction must not mutate an already prepared immutable program"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn convenience_preparation_has_no_hidden_lut_residency() {
        let path = temporary_cube("mondrian-prepared-uncached-lut");
        let effect = bound_lut_effect(&path);
        let first = PreparedEffectProgram::prepare(
            std::slice::from_ref(&effect),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare first uncached program");
        let second =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .expect("prepare second uncached program");

        assert!(
            !Arc::ptr_eq(
                &prepared_lut_from_program(&first),
                &prepared_lut_from_program(&second),
            ),
            "convenience preparation must not borrow process-global residency"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn immutable_resource_is_prepared_once_for_many_frames() {
        let effect_type = EffectType::External("plugin.prepared.resource_once".to_owned());
        let prepare_count = Arc::new(AtomicUsize::new(0));
        let prepare_count_for_factory = Arc::clone(&prepare_count);
        let preparer: EffectGraphPreparer = Arc::new(move |_, _, _| {
            prepare_count_for_factory.fetch_add(1, Ordering::SeqCst);
            let evaluator: EffectGraphBuilder = Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.5 });
                Ok(())
            });
            Ok(PreparedEffectEvaluator::new(evaluator).with_dependency(
                EffectResourceDependency::ExtensionManaged { identity: "resource-v1".to_owned() },
            ))
        });
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Prepared Resource",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                resource_lifetime: EffectResourceLifetime::PreparedProgram,
                ..cpu_linear_contract()
            })
            .with_prepared_graph_builder(preparer),
        )
        .expect("register extension");

        let program = PreparedEffectProgram::prepare(
            &[EffectNode::new(effect_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare program");
        assert!(program.has_external_dependencies());
        let count_after_registry_stable_prepare = prepare_count.load(Ordering::SeqCst);
        assert!(count_after_registry_stable_prepare >= 1);
        program.evaluate(tt(1)).expect("frame one");
        program.evaluate(tt(2)).expect("frame two");
        assert_eq!(
            prepare_count.load(Ordering::SeqCst),
            count_after_registry_stable_prepare,
            "frame evaluation must reuse the successfully prepared immutable resource"
        );
    }

    #[test]
    fn prepared_dependency_rejects_frame_lifetime_declaration() {
        let effect_type =
            EffectType::External("plugin.prepared.invalid_resource_lifetime".to_owned());
        let preparer: EffectGraphPreparer = Arc::new(|_, _, _| {
            Ok(
                PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))).with_dependency(
                    EffectResourceDependency::ExtensionManaged {
                        identity: "resource-with-invalid-lifetime".to_owned(),
                    },
                ),
            )
        });
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Invalid Resource Lifetime",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(cpu_linear_contract())
            .with_prepared_graph_builder(preparer),
        )
        .expect("register invalid resource definition");

        assert!(matches!(
            PreparedEffectProgram::prepare(
                &[EffectNode::new(effect_type)],
                &[],
                WorkingColorSpace::LinearRec709,
            ),
            Err(EffectGraphBuildError::ExecutionContractViolation {
                violation,
                ..
            }) if matches!(
                *violation,
                crate::EffectExecutionContractViolation::ResourceLifetimeTooShort { .. }
            )
        ));
    }

    #[test]
    fn animated_values_reuse_topology_and_change_frame_graph() {
        let mut effect = EffectNode::with_defaults(EffectType::GaussianBlur);
        let radius_id = EffectType::GaussianBlur.parameter_id("radius").expect("radius ID");
        let (_, property) = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.parameter_id() == &radius_id)
            .expect("radius property");
        let path = property.descriptor.path.clone();
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(0), PropertyValue::Float(2.0)))
            .expect("first key");
        effect
            .properties
            .set_keyframe(&path, Keyframe::linear(tt(10), PropertyValue::Float(8.0)))
            .expect("second key");

        let program =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .expect("prepare animated program");
        assert!(!program.has_external_dependencies());
        let retained_before = program.retained_bytes_estimate();
        let first = program.evaluate(tt(2)).expect("first frame");
        let second = program.evaluate(tt(8)).expect("second frame");
        assert_ne!(first.signature_hash(), second.signature_hash());
        assert_eq!(program.retained_bytes_estimate(), retained_before);
        for (frame, radius) in [(&first, 3.2), (&second, 6.8)] {
            let halo = crate::adjustment::gaussian_blur_input_halo(radius).unwrap();
            assert_eq!(
                frame.execution_envelope().aggregate().roi_propagation,
                crate::EffectRoiPropagation::Expand {
                    horizontal_pixels: halo,
                    vertical_pixels: halo
                }
            );
        }
    }

    #[test]
    fn dynamic_topology_residency_is_session_owned_and_program_charge_is_immutable() {
        let program = dynamic_topology_program("plugin.prepared.session_topology_owner");
        let retained_before = program.retained_bytes_estimate();
        let mut preview = EffectExecutionSession::new(topology_session_config(10, 2 * 1024 * 1024));
        let mut export = EffectExecutionSession::new(topology_session_config(10, 2 * 1024 * 1024));
        preview.bind_generation(11);
        export.bind_generation(29);

        let preview_first = program
            .evaluate_with_session(tt(1), &mut preview)
            .expect("prepare Preview topology");
        let preview_second = program
            .evaluate_with_session(tt(2), &mut preview)
            .expect("reuse Preview topology");
        assert_eq!(
            preview_first.signature_hash(),
            preview_second.signature_hash()
        );
        assert_eq!(preview.diagnostics().topology_entries, 1);
        assert!(preview.diagnostics().topology_bytes <= preview.diagnostics().max_topology_bytes);
        assert!(preview.diagnostics().cache_entries <= preview.diagnostics().max_cache_entries);
        assert!(preview.diagnostics().cache_bytes <= preview.diagnostics().max_cache_bytes);
        assert_eq!(export.diagnostics().topology_entries, 0);
        assert_eq!(program.retained_bytes_estimate(), retained_before);

        program
            .evaluate_with_session(tt(1), &mut export)
            .expect("prepare independent Export topology");
        assert_eq!(export.diagnostics().topology_entries, 1);
        preview.clear_pixel_caches();
        assert_eq!(
            preview.diagnostics().topology_entries,
            1,
            "clearing pixel caches must retain frame-independent topology residency"
        );
        assert_eq!(
            export.diagnostics().topology_entries,
            1,
            "one owner cannot evict another owner's topology residency"
        );

        program
            .evaluate_with_session(tt(1), &mut preview)
            .expect("reuse retained Preview topology");
        assert_eq!(preview.diagnostics().topology_entries, 1);
        preview.bind_generation(12);
        assert_eq!(
            preview.diagnostics().topology_entries,
            1,
            "generation rotation must retain frame-independent topology residency"
        );

        export.reconfigure(topology_session_config(0, 0));
        assert_eq!(export.diagnostics().topology_entries, 0);
        assert_eq!(export.diagnostics().topology_bytes, 0);
        assert_eq!(program.retained_bytes_estimate(), retained_before);
    }

    #[test]
    fn temporal_preparation_reuses_owner_topology_and_rotates_with_generation() {
        let program = dynamic_temporal_topology_program("plugin.prepared.temporal_topology_owner");
        let extent = crate::EffectFrameExtent::new(8, 4);
        let request = crate::EffectTemporalExecutionRequest::new(
            11,
            crate::EffectExecutionContinuity::Continuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            mondrian_core::ExecutionCancellationToken::new(),
        );
        let mut session = EffectExecutionSession::new(topology_session_config(10, 2 * 1024 * 1024));

        let first = session
            .prepare_temporal_frame_execution(&program, &request, |_| Ok(1))
            .expect("prepare first temporal frame");
        assert_eq!(first.demands().requests().len(), 2);
        assert_eq!(session.diagnostics().generation, Some(11));
        assert_eq!(
            session.diagnostics().topology_entries,
            1,
            "root and sampled evaluations must share one retained dynamic topology"
        );

        session
            .prepare_temporal_frame_execution(&program, &request, |_| Ok(1))
            .expect("reuse temporal topology");
        assert_eq!(
            session.diagnostics().topology_entries,
            1,
            "repeated preparation in one generation must not duplicate topology residency"
        );

        let next_request = crate::EffectTemporalExecutionRequest::new(
            12,
            crate::EffectExecutionContinuity::Discontinuous,
            TimelineTime::ONE,
            extent,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            mondrian_core::ExecutionCancellationToken::new(),
        );
        session
            .prepare_temporal_frame_execution(&program, &next_request, |_| Ok(1))
            .expect("prepare next generation");
        assert_eq!(session.diagnostics().generation, Some(12));
        assert_eq!(
            session.diagnostics().topology_entries,
            1,
            "generation rotation must clear and rebuild, not accumulate, residency"
        );
    }

    #[test]
    fn over_budget_dynamic_topology_executes_without_entering_residency() {
        let program = dynamic_topology_program("plugin.prepared.oversize_topology");
        let reference = program.evaluate(tt(1)).expect("uncached reference");
        let retained_before = program.retained_bytes_estimate();
        let mut session = EffectExecutionSession::new(topology_session_config(5, 5));
        session.bind_generation(1);

        let first = program
            .evaluate_with_session(tt(1), &mut session)
            .expect("oversize topology still executes");
        let second = program
            .evaluate_with_session(tt(1), &mut session)
            .expect("oversize topology recompiles correctly");
        assert_eq!(first.signature_hash(), reference.signature_hash());
        assert_eq!(second.signature_hash(), reference.signature_hash());
        assert_eq!(session.diagnostics().topology_entries, 0);
        assert_eq!(session.diagnostics().topology_bytes, 0);
        assert_eq!(program.retained_bytes_estimate(), retained_before);
    }

    #[test]
    fn stack_contract_aggregates_exact_modes_determinism_and_roi() {
        let deterministic_type = EffectType::External("plugin.prepared.contract_a".to_owned());
        let seeded_type = EffectType::External("plugin.prepared.contract_b".to_owned());
        let evaluator: EffectGraphBuilder = Arc::new(|_, _, _| Ok(()));
        register_effect_definition(
            EffectDefinition::new(
                deterministic_type.key(),
                "A",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32.union(EffectExecutionModes::GPU_F32),
                roi_propagation: EffectRoiPropagation::Expand {
                    horizontal_pixels: 2,
                    vertical_pixels: 3,
                },
                ..cpu_linear_contract()
            })
            .with_graph_builder(Arc::clone(&evaluator)),
        )
        .expect("register A");
        register_effect_definition(
            EffectDefinition::new(
                seeded_type.key(),
                "B",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                determinism: EffectDeterminism::FrameSeeded,
                roi_propagation: EffectRoiPropagation::Expand {
                    horizontal_pixels: 5,
                    vertical_pixels: 7,
                },
                ..cpu_linear_contract()
            })
            .with_graph_builder(evaluator),
        )
        .expect("register B");

        let program = PreparedEffectProgram::prepare(
            &[
                EffectNode::new(deterministic_type),
                EffectNode::new(seeded_type),
            ],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare stack");
        let contract = program.execution_contract();
        assert_eq!(contract.execution_modes, EffectExecutionModes::CPU_F32);
        assert_eq!(contract.determinism, EffectDeterminism::FrameSeeded);
        assert_eq!(
            contract.roi_propagation,
            EffectRoiPropagation::Expand { horizontal_pixels: 7, vertical_pixels: 10 }
        );
        let compiled = program.evaluate(tt(1)).expect("bind identity stages");
        assert_eq!(compiled.stage_bindings().len(), 2);
        assert!(compiled
            .stage_bindings()
            .iter()
            .all(|binding| binding.emitted_nodes().is_empty()
                && binding.input_value() == EffectGraphNodeId(0)
                && binding.output_value() == EffectGraphNodeId(0)));
    }

    #[test]
    fn general_dag_definition_binds_every_emitted_value_to_one_stage() {
        let effect_type = EffectType::External("plugin.prepared.bound_general_dag".to_owned());
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Bound DAG",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                topology: EffectGraphTopology::GeneralDag,
                ..cpu_linear_contract()
            })
            .with_branching_graph_builder(Arc::new(|_, _, graph| {
                let source = graph.current_output();
                let left = graph.add_unary_from(
                    source,
                    EffectRenderOp::Vignette { intensity: 0.2, feather: 0.8 },
                );
                let right = graph.add_unary_from(
                    source,
                    EffectRenderOp::Vignette { intensity: 0.4, feather: 0.6 },
                );
                let output = graph.add_blend(left, right, BlendMode::Normal, 0.5);
                graph.set_current_output(output);
                Ok(())
            })),
        )
        .expect("register DAG definition");

        let compiled = PreparedEffectProgram::prepare(
            &[EffectNode::new(effect_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare DAG")
        .evaluate(tt(1))
        .expect("bind DAG");
        let binding = &compiled.stage_bindings()[0];
        assert_eq!(binding.stage_index(), 0);
        assert_eq!(binding.input_value(), EffectGraphNodeId(0));
        assert_eq!(
            binding.output_value(),
            compiled.graph().output.expect("output")
        );
        assert_eq!(binding.emitted_nodes().len(), 3);
        assert!(binding.emitted_nodes().iter().all(|node_id| {
            compiled
                .node_execution_modes(*node_id)
                .is_some_and(|modes| modes == EffectExecutionModes::CPU_F32)
        }));
    }

    #[test]
    fn heterogeneous_backend_chain_remains_valid_and_retains_stage_contracts() {
        let cpu_type = EffectType::External("plugin.prepared.heterogeneous_cpu".to_owned());
        let gpu_type = EffectType::External("plugin.prepared.heterogeneous_gpu".to_owned());
        let cpu_evaluator: EffectGraphBuilder = Arc::new(|_, _, graph| {
            graph.append_unary(EffectRenderOp::GaussianBlur { radius: 1.0 });
            Ok(())
        });
        let gpu_evaluator: EffectGraphBuilder = Arc::new(|_, _, graph| {
            graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.75 });
            Ok(())
        });
        register_effect_definition(
            EffectDefinition::new(
                cpu_type.key(),
                "CPU",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                roi_propagation: EffectRoiPropagation::Expand {
                    horizontal_pixels: 3,
                    vertical_pixels: 3,
                },
                ..cpu_linear_contract()
            })
            .with_graph_builder(cpu_evaluator),
        )
        .expect("register CPU definition");
        register_effect_definition(
            EffectDefinition::new(
                gpu_type.key(),
                "GPU",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::GPU_F32,
                ..cpu_linear_contract()
            })
            .with_graph_builder(gpu_evaluator),
        )
        .expect("register GPU definition");

        let program = PreparedEffectProgram::prepare(
            &[EffectNode::new(cpu_type), EffectNode::new(gpu_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("heterogeneous preparation is valid");
        assert!(program.execution_envelope().requires_execution_transitions());
        assert_eq!(program.execution_envelope().stages().len(), 2);
        assert!(program.execution_envelope().homogeneous_processing_backends().is_empty());

        let graph = program.evaluate(tt(1)).expect("bind heterogeneous graph");
        assert_eq!(graph.stage_bindings().len(), 2);
        let cpu_node = graph.stage_bindings()[0].emitted_nodes()[0];
        let gpu_node = graph.stage_bindings()[1].emitted_nodes()[0];
        assert_eq!(
            graph.node_execution_modes(cpu_node),
            Some(EffectExecutionModes::CPU_F32)
        );
        assert_eq!(
            graph.node_execution_modes(gpu_node),
            Some(EffectExecutionModes::GPU_F32)
        );
        assert!(matches!(
            crate::apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(3, 3),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.0, 0.0, 0.0, 1.0]; 9]
                ),
                &graph,
                0
            ),
            Err(crate::EffectFloatExecutionError::ExecutionContract(
                crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                    stage_index: 1,
                    backend: crate::EffectProcessingBackend::Cpu,
                    precision: crate::EffectWorkingPrecision::Float32,
                    admitted: crate::EffectExecutionModes::GPU_F32,
                }
            ))
        ));
        assert!(matches!(
            crate::lower_effect_graph_to_gpu_plan(&graph),
            Err(crate::EffectGpuPlanBlocker::ExecutionContract(
                crate::EffectExecutionAdmissionError::ExecutionModeNotAdmitted {
                    stage_index: 0,
                    backend: crate::EffectProcessingBackend::Gpu,
                    precision: crate::EffectWorkingPrecision::Float32,
                    admitted: crate::EffectExecutionModes::CPU_F32,
                }
            ))
        ));
    }

    #[test]
    fn stateful_contract_prepares_but_single_frame_executor_fails_closed() {
        let effect_type = EffectType::External("plugin.prepared.stateful".to_owned());
        register_effect_definition(
            EffectDefinition::new(
                effect_type.key(),
                "Stateful",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                state_model: EffectStateModel::StatefulSequential,
                resource_lifetime: EffectResourceLifetime::ContinuitySession,
                ..cpu_linear_contract()
            })
            .with_graph_builder(Arc::new(|_, _, graph| {
                graph.append_unary(EffectRenderOp::Vignette { intensity: 0.25, feather: 0.5 });
                Ok(())
            })),
        )
        .expect("register stateful definition");

        let program = PreparedEffectProgram::prepare(
            &[EffectNode::new(effect_type)],
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("valid stateful author contract prepares");
        let graph = program.evaluate(tt(1)).expect("compile stateful graph");
        assert_eq!(
            graph
                .plan_execution_demand(
                    tt(1),
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectPixelRoi::new(0, 0, 1, 1),
                )
                .expect("stateful demand")
                .obligations()
                .state_model(),
            EffectStateModel::StatefulSequential
        );
        assert!(matches!(
            crate::apply_compiled_effect_graph_rgba_f32(
                crate::EffectFloatFrameView::new(
                    crate::EffectFrameExtent::new(1, 1),
                    crate::EffectValueFormat::new(
                        crate::EffectWorkingPrecision::Float32,
                        crate::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &[[0.0, 0.0, 0.0, 1.0]]
                ),
                &graph,
                0
            ),
            Err(crate::EffectFloatExecutionError::ExecutionContract(
                crate::EffectExecutionAdmissionError::ContinuitySessionRequired
            ))
        ));
    }

    #[test]
    fn prepared_custom_processor_is_immutable_across_definition_replacement() {
        let effect_type = EffectType::External("plugin.prepared.immutable_processor".to_owned());
        let definition = |red: u8| {
            EffectDefinition::new(
                effect_type.key(),
                "Immutable Processor",
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_U8,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..cpu_linear_contract()
            })
            .with_custom_render_processor(
                Arc::new(|_, _| Ok(Some(serde_json::json!({})))),
                Arc::new(move |pixels, _, _, _, _| {
                    for pixel in pixels.chunks_exact_mut(4) {
                        pixel[0] = red;
                    }
                    Ok(())
                }),
            )
        };

        register_effect_definition(definition(17)).expect("register first processor");
        let effect = EffectNode::new(effect_type.clone());
        let first = PreparedEffectProgram::prepare(
            std::slice::from_ref(&effect),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .expect("prepare first processor");
        let first_graph = first.evaluate(tt(1)).expect("bind first processor");

        register_effect_definition(definition(203)).expect("replace processor definition");
        let second =
            PreparedEffectProgram::prepare(&[effect], &[], WorkingColorSpace::LinearRec709)
                .expect("prepare replacement processor");
        let second_graph = second.evaluate(tt(1)).expect("bind replacement processor");

        let input = [0, 0, 0, 255];
        let first_output = crate::apply_compiled_effect_graph(&input, 1, 1, &first_graph, 0)
            .expect("execute retained first processor");
        let second_output = crate::apply_compiled_effect_graph(&input, 1, 1, &second_graph, 0)
            .expect("execute replacement processor");
        assert_eq!(first_output[0], 17);
        assert_eq!(second_output[0], 203);
        assert_ne!(first_graph.signature_hash(), second_graph.signature_hash());
    }
}
