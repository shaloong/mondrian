use super::*;
use crate::*;
use mondrian_core::automation::{InterpolationType, PropertyDescriptor, PropertyValue};
use mondrian_core::{Rational, SampleAspectRatio, WorkingColorSpace};
use std::sync::atomic::AtomicUsize;

#[derive(Debug)]
struct Declaration {
    role: EffectFloatProcessorInputRole,
    family: EffectProcessorOccurrenceKind,
}
impl Default for Declaration {
    fn default() -> Self {
        Self {
            role: EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(2).unwrap()),
            family: EffectProcessorOccurrenceKind::VideoTransition,
        }
    }
}
impl EffectFloatProcessorFactory for Declaration {
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        self.family
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        self.role
    }
    fn requires_input_service(&self) -> bool {
        true
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::NATIVE_FLOAT
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(64, 32)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        panic!("registry/author preparation must not create a processor instance")
    }
}

fn geometry() -> EffectProjectGeometry {
    EffectProjectGeometry::new(4, 2, SampleAspectRatio::SQUARE).unwrap()
}
fn range() -> TimelineTimeRange {
    TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(2, 1).unwrap()).unwrap()
}
fn context() -> EffectTransitionEvalContext {
    EffectTransitionEvalContext {
        effect: EffectEvalContext {
            time: TimelineTime::new(3, 16).unwrap(),
            working_color_space: WorkingColorSpace::LinearRec709,
            frame_context: Some(
                EffectFrameContext::new(Rational::new(16, 1), geometry(), range()).unwrap(),
            ),
        },
        progress: FlatTransitionProgress {
            elapsed: TimelineTime::new(3, 16).unwrap(),
            duration: range().duration,
        },
        input_ranges: [range(); 2],
    }
}
fn definition(key: &str, calls: Arc<AtomicUsize>) -> EffectDefinition {
    let mut bag = PropertyBag::default();
    bag.define(PropertyDescriptor::try_new("gain", "Gain", PropertyValue::Double(0.25)).unwrap());
    EffectDefinition::new(
        key,
        "Registered Transition",
        bag,
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_video_transition_processor_factory(
        Arc::new(move |author, frame| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(frame.effect.time, context().effect.time);
            if author.params.get("panic").and_then(serde_json::Value::as_bool) == Some(true) {
                panic!("provider parameter failure");
            }
            let value =
                author.properties.evaluate("gain", frame.effect.time).ok_or("missing gain")?;
            Ok(serde_json::json!({"gain":value,"progress":frame.progress.normalized_f64()}))
        }),
        Arc::new(Declaration::default()),
        std::mem::size_of::<Declaration>(),
    )
    .with_extension_contract(EffectExtensionContract::new("fixture-v1"))
}
fn key() -> String {
    format!("test.transition.registry.{}", VideoTransitionId::new())
}
fn instantiate(key: &str) -> Arc<FlatVideoTransitionDefinitionSnapshot> {
    Arc::new(instantiate_video_transition_definition(key, Some(geometry())).unwrap())
}
fn prepare(
    author: Arc<FlatVideoTransitionDefinitionSnapshot>,
    id: VideoTransitionId,
) -> PreparedVideoTransitionEvaluator {
    prepare_video_transition_evaluator(id, author, geometry()).unwrap()
}

#[test]
fn prepared_transition_binding_borrows_its_own_binary_author_state() {
    let key = key();
    let mut definition = definition(&key, Arc::new(AtomicUsize::new(0)));
    let id = ParameterId::new_static("test.transition.binary");
    definition.default_properties.define(
        PropertyDescriptor::new(
            "binary",
            "Binary",
            PropertyValue::Bytes(ParameterBytes::new(Vec::new()).unwrap()),
        )
        .with_parameter_id(id.clone())
        .with_animatable(true),
    );
    register_effect_definition(definition).unwrap();
    let mut author = (*instantiate(&key)).clone();
    let value = ParameterBytes::new(vec![0, 0x8f, 0xff]).unwrap();
    author
        .properties
        .set_static_value("binary", PropertyValue::Bytes(value.clone()))
        .unwrap();
    author.properties.enable_animation("binary", TimelineTime::ZERO).unwrap();
    let boundary = TimelineTime::ONE;
    let replacement = ParameterBytes::new(vec![0x90]).unwrap();
    author
        .properties
        .write_value(
            "binary",
            boundary,
            PropertyValue::Bytes(replacement.clone()),
            mondrian_core::automation::InterpolationType::Hold,
        )
        .unwrap();
    let compiled = prepare(Arc::new(author), VideoTransitionId::new());
    for (time, expected) in [(context().effect.time, &value), (boundary, &replacement)] {
        let binding = compiled.binding_at(time);
        let values = binding.binary_parameters().unwrap();
        assert!(std::ptr::eq(
            values[&id].value.as_slice(),
            expected.as_slice()
        ));
        assert!(binding
            .named_inputs()
            .unwrap()
            .shares_origin(compiled.binding().named_inputs().unwrap()));
    }
    assert!(compiled.evaluate(context()).unwrap().get("binary").is_none());
}

#[test]
fn original_registry_keeps_transition_author_state_and_clip_admission_separate() {
    let key = key();
    let calls = Arc::new(AtomicUsize::new(0));
    register_effect_definition(definition(&key, calls.clone())).unwrap();
    assert!(effect_definition_by_key(&key).unwrap().supports_video_transition_evaluation());
    assert!(!effect_library_types().iter().any(|kind| kind.key() == key));
    assert!(matches!(
        instantiate_effect_node(EffectType::External(key.clone())),
        Err(EffectInstantiationError::DefinitionNotAuthorable { .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let author = instantiate(&key);
    let second = instantiate(&key);
    assert_ne!(
        author.properties.iter().next().unwrap().1.track_id,
        second.properties.iter().next().unwrap().1.track_id
    );
    let id = VideoTransitionId::new();
    let prepared = prepare(author.clone(), id);
    assert_eq!(prepared.binding().author_occurrence_id(), Some(id.into()));
    assert!(prepared.binding().occurrence_id().is_none());
    let first = prepared.evaluate(context()).unwrap();
    let mut edited = (*author).clone();
    edited
        .properties
        .write_value(
            "gain",
            TimelineTime::ZERO,
            PropertyValue::Double(0.75),
            InterpolationType::Linear,
        )
        .unwrap();
    let edited = prepare(Arc::new(edited), id);
    assert_ne!(edited.evaluate(context()).unwrap(), first);
    assert_eq!(
        prepared.evaluate(context()).unwrap(),
        first,
        "the original snapshot remains authoritative"
    );
}

#[test]
fn factory_revision_survives_preparation_and_unrelated_registration_but_provenance_does_not() {
    let key = key();
    let calls = Arc::new(AtomicUsize::new(0));
    let recipe = definition(&key, calls.clone());
    register_effect_definition(recipe.clone()).unwrap();
    let author = instantiate(&key);
    let id = VideoTransitionId::new();
    let first = prepare(author.clone(), id);
    let second = prepare(author.clone(), id);
    assert_eq!(first.binding().revision(), second.binding().revision());
    assert!(!first
        .binding()
        .named_inputs()
        .unwrap()
        .shares_origin(second.binding().named_inputs().unwrap()));
    register_effect_definition(definition(&self::key(), calls)).unwrap();
    assert_eq!(
        first.binding().revision(),
        prepare(author.clone(), id).binding().revision()
    );
    register_effect_definition(recipe).unwrap();
    assert_ne!(
        first.binding().revision(),
        prepare(author, id).binding().revision()
    );
}

#[test]
fn schema_and_frame_refusal_happen_before_parameter_callbacks() {
    let key = key();
    let calls = Arc::new(AtomicUsize::new(0));
    register_effect_definition(definition(&key, calls.clone())).unwrap();
    let author = instantiate(&key);
    let id = VideoTransitionId::new();
    let mut malformed = (*author).clone();
    malformed
        .properties
        .define(PropertyDescriptor::try_new("extra", "Extra", PropertyValue::Bool(false)).unwrap());
    assert!(
        matches!(prepare_video_transition_evaluator(id,Arc::new(malformed),geometry()),Err(EffectGraphBuildError::VideoTransitionDefinition{transition_id,..}) if transition_id==id)
    );
    let prepared = prepare(author, id);
    let mut bad = context();
    bad.progress.duration = TimelineTime::ZERO;
    assert!(prepared.evaluate(bad).is_err());
    bad = context();
    bad.effect.frame_context = None;
    assert!(prepared.evaluate(bad).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn panic_quarantine_remains_bound_to_the_original_definition_generation() {
    let key = key();
    let calls = Arc::new(AtomicUsize::new(0));
    let recipe = definition(&key, calls.clone());
    register_effect_definition(recipe.clone()).unwrap();
    let mut author = (*instantiate(&key)).clone();
    author.params = serde_json::json!({"panic":true});
    let author = Arc::new(author);
    let old = prepare(author.clone(), VideoTransitionId::new());
    register_effect_definition(recipe).unwrap();
    let current = prepare(author, VideoTransitionId::new());
    assert!(old.evaluate(context()).is_err());
    assert!(
        !effect_extension_runtime_status(&key).unwrap().disabled,
        "old prepared programs cannot quarantine their replacement"
    );
    assert!(current.evaluate(context()).is_err());
    assert!(effect_extension_runtime_status(&key).unwrap().disabled);
    let before = calls.load(Ordering::SeqCst);
    assert!(current.evaluate(context()).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), before);
    assert!(prepare_video_transition_evaluator(
        VideoTransitionId::new(),
        instantiate_unavailable(&key),
        geometry()
    )
    .is_err());
}

fn instantiate_unavailable(key: &str) -> Arc<FlatVideoTransitionDefinitionSnapshot> {
    let (properties, params) = effect_definition_by_key(key)
        .unwrap()
        .instantiate_author_state(Some(geometry()))
        .unwrap();
    Arc::new(FlatVideoTransitionDefinitionSnapshot {
        definition: FlatVideoTransitionDefinition::External { definition_id: key.to_owned() },
        properties,
        params,
    })
}

#[test]
fn quarantined_definition_refuses_before_contextual_defaults_or_factory_callbacks() {
    let key = key();
    let initializers = Arc::new(AtomicUsize::new(0));
    let seen = initializers.clone();
    let recipe = definition(&key, Arc::new(AtomicUsize::new(0)))
        .with_project_properties(
            Arc::new(move |_, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            0,
        )
        .with_video_transition_processor_factory(
            Arc::new(|_, _| panic!("quarantine the actual parameter builder")),
            Arc::new(Declaration::default()),
            std::mem::size_of::<Declaration>(),
        );
    register_effect_definition(recipe).unwrap();
    let author = instantiate(&key);
    let prepared = prepare(author.clone(), VideoTransitionId::new());
    assert!(prepared.evaluate(context()).is_err());
    assert!(effect_extension_runtime_status(&key).unwrap().disabled);
    let before = initializers.load(Ordering::SeqCst);
    assert!(
        prepare_video_transition_evaluator(VideoTransitionId::new(), author, geometry()).is_err()
    );
    assert_eq!(initializers.load(Ordering::SeqCst), before);
}

#[test]
fn incompatible_provider_shapes_never_enter_the_original_registry() {
    for provider in [
        Declaration {
            role: EffectFloatProcessorInputRole::NoImage,
            ..Declaration::default()
        },
        Declaration {
            role: EffectFloatProcessorInputRole::SingleImage,
            ..Declaration::default()
        },
        Declaration {
            role: EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(3).unwrap()),
            ..Declaration::default()
        },
        Declaration {
            family: EffectProcessorOccurrenceKind::Effect,
            ..Declaration::default()
        },
    ] {
        let key = key();
        let recipe = definition(&key, Arc::new(AtomicUsize::new(0)))
            .with_video_transition_processor_factory(
                Arc::new(|_, _| panic!("invalid provider must not call parameter compilation")),
                Arc::new(provider),
                std::mem::size_of::<Declaration>(),
            );
        assert!(matches!(
            register_effect_definition(recipe),
            Err(EffectDefinitionError::InvalidExecutionContract { .. })
        ));
        assert!(effect_definition_by_key(&key).is_none());
    }
}

#[test]
fn cache_charge_includes_captured_resources_and_original_author_backing() {
    let key = key();
    let mut recipe = definition(&key, Arc::new(AtomicUsize::new(0)));
    register_effect_definition(recipe.clone()).unwrap();
    let author = instantiate(&key);
    let id = VideoTransitionId::new();
    let first = prepare(author.clone(), id);
    assert!(Arc::ptr_eq(first.author_snapshot(), &author));
    let charge = first.retained_bytes_estimate();

    // A new registered generation retains an explicit immutable native/template
    // payload. Reusing an Arc must not make another cache owner's charge vanish.
    let capture_bytes = 128 * 1024;
    let Some(EffectEvaluatorFactory::Transition(factory)) = &mut recipe.evaluator_factory else {
        unreachable!()
    };
    factory.retained_resource_bytes += capture_bytes;
    register_effect_definition(recipe).unwrap();
    let second = prepare(author.clone(), id);
    assert_eq!(second.retained_bytes_estimate(), charge + capture_bytes);
    assert_eq!(
        second.clone().retained_bytes_estimate(),
        second.retained_bytes_estimate()
    );

    let mut large_author = (*author).clone();
    let payload = "retained author parameter".repeat(8192);
    large_author.params["payload"] = payload.clone().into();
    let large = prepare(Arc::new(large_author), id);
    assert!(large.retained_bytes_estimate() >= second.retained_bytes_estimate() + payload.len());
}
