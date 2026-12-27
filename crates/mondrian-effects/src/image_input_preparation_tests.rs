//! Selection identity, program provenance and the original entering-value path.
use super::*;

fn port(name: &str) -> EffectImageInputPort {
    EffectImageInputPort {
        name: name.into(),
        nominal_range: EffectImageInputNominalRange::Unbounded,
    }
}

fn input_ports() -> Vec<EffectImageInputPort> {
    vec![port("Left"), port("Right")]
}

fn image_factory(counts: &Arc<Counts>) -> Arc<dyn EffectFloatProcessorFactory> {
    Arc::new(Factory {
        counts: counts.clone(),
        declared_role: role(),
        contract: EffectAlphaContract::NATIVE_FLOAT,
        family: EffectProcessorOccurrenceKind::Effect,
        nested: None,
        scale: EffectImageScaleRequirement::Any,
        recursive_target: None,
    })
}

fn definition(counts: &Arc<Counts>, selections: &Arc<AtomicUsize>, key: &str) -> EffectDefinition {
    let factory = image_factory(counts);
    let selections = selections.clone();
    EffectDefinition::new(
        key,
        "Selected image inputs",
        Default::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        ..EffectExecutionContract::IDENTITY
    })
    .with_image_input_processor_factory(
        Box::new([]),
        Arc::new(|effect, _, _| Ok(Some(effect.params.clone()))),
        Arc::new(move |_| {
            selections.fetch_add(1, Ordering::SeqCst);
            Ok(factory.clone())
        }),
        std::mem::size_of::<Factory>(),
    )
}

fn program(
    effects: &[EffectNode],
    layouts: &[PreparedEffectImageInputs],
) -> std::result::Result<PreparedEffectProgram, EffectGraphBuildError> {
    let cache = LutPreparationCache::uncached();
    PreparedEffectProgram::prepare_hierarchical_with_resources(
        effects,
        &[],
        &[],
        &[],
        mondrian_core::WorkingColorSpace::LinearRec709,
        None,
        EffectPreparationContext::new(&cache).with_image_inputs(layouts),
        false,
    )
}

fn execute(
    program: &PreparedEffectProgram,
    id: mondrian_core::EffectId,
    counts: &Arc<Counts>,
    session: &mut EffectExecutionSession,
) {
    let calls = Cell::new(0);
    let fail = Cell::new(false);
    let cancel = Cell::new(false);
    let stopped = Cell::new(false);
    let mut service = Service {
        expected: program.named_image_input_binding(id).unwrap(),
        calls: &calls,
        fail: &fail,
        cancel: &cancel,
        stopped: &stopped,
        second: None,
        counts,
        domain: None,
        absent: false,
        absence_representation: None,
    };
    let graph = program
        .evaluate_with_session(TimelineTime::new(3, 8).unwrap(), session)
        .unwrap();
    let mut control = EffectProcessorControl::uncancelled();
    let output = control
        .with_borrowed_input_service(&mut service, |control| {
            session.generate_compiled_rgba_f32(
                staging().extent(),
                format(ColorFrameAlpha::StraightFloat),
                ImageSampling::UNIT_SQUARE,
                &graph,
                13,
                control,
            )
        })
        .unwrap();
    assert_eq!(output.pixels(), &[[3.25, -0.5, 2., 1.]]);
    assert_eq!(
        calls.get(),
        usize::from(program.named_image_input_binding(id).unwrap().slot_count().get())
    );
}

#[test]
fn parameter_reprepare_reuses_factory_and_bank_with_fresh_program_provenance() {
    let counts = Arc::new(Counts::default());
    let selections = Arc::new(AtomicUsize::new(0));
    let key = format!("test.image-preparation.{}", mondrian_core::EffectId::new());
    register_effect_definition(definition(&counts, &selections, &key)).unwrap();
    let mut author = EffectNode::new(EffectType::External(key));
    let selected = effect_definition(&author.effect_type).unwrap();
    let layout = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    let first = program(std::slice::from_ref(&author), std::slice::from_ref(&layout)).unwrap();
    author.params = serde_json::json!({"author_parameter": 0.375});
    let same = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            first.image_input_layout(author.id),
        )
        .unwrap();
    assert_eq!(layout.provider_revision(), same.provider_revision());
    let second = program(std::slice::from_ref(&author), &[same]).unwrap();
    let old = first.named_image_input_binding(author.id).unwrap();
    let new = second.named_image_input_binding(author.id).unwrap();
    assert!(
        !old.shares_origin(new),
        "factory reuse must not authorize another Program snapshot"
    );
    assert!(first.input_for_named_processor(old).is_some());
    assert!(second.input_for_named_processor(old).is_none());
    assert!(first.input_for_named_processor(new).is_none());
    let mut session = EffectExecutionSession::default();
    execute(&first, author.id, &counts, &mut session);
    execute(&second, author.id, &counts, &mut session);
    assert_eq!(selections.load(Ordering::SeqCst), 1);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
    assert_eq!(counts.dsp.load(Ordering::SeqCst), 2);
}

#[test]
fn different_ports_or_clock_do_not_reuse_an_equal_arity_factory_selection() {
    let counts = Arc::new(Counts::default());
    let selections = Arc::new(AtomicUsize::new(0));
    let key = format!("test.image-layout.{}", mondrian_core::EffectId::new());
    register_effect_definition(definition(&counts, &selections, &key)).unwrap();
    let author = EffectNode::new(EffectType::External(key));
    let selected = effect_definition(&author.effect_type).unwrap();
    let first = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    let ports = [port("Detail"), port("Right")];
    let changed = selected
        .prepare_image_inputs(
            &author,
            &ports,
            EffectProcessorInputClock::Clip,
            Some(&first),
        )
        .unwrap();
    let clock = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Sequence,
            Some(&first),
        )
        .unwrap();
    assert_ne!(first.provider_revision(), changed.provider_revision());
    assert_ne!(first.provider_revision(), clock.provider_revision());
    let a = program(std::slice::from_ref(&author), &[first]).unwrap();
    let b = program(std::slice::from_ref(&author), &[changed]).unwrap();
    assert_ne!(a.dependency_identity(), b.dependency_identity());
    let mut session = EffectExecutionSession::default();
    execute(&a, author.id, &counts, &mut session);
    execute(&b, author.id, &counts, &mut session);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 2);
}

#[test]
fn nominal_range_changes_keep_factory_identity_without_clamping_actual_fetches() {
    let counts = Arc::new(Counts::default());
    let selections = Arc::new(AtomicUsize::new(0));
    let key = format!("test.image-nominal.{}", mondrian_core::EffectId::new());
    register_effect_definition(definition(&counts, &selections, &key)).unwrap();
    let author = EffectNode::new(EffectType::External(key));
    let definition = effect_definition(&author.effect_type).unwrap();
    let first = definition
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    let mut ports = input_ports();
    let range = mondrian_core::TimelineTimeRange::new(
        TimelineTime::ZERO,
        TimelineTime::new(1, 16).unwrap(),
    )
    .unwrap();
    for port in &mut ports {
        port.nominal_range = EffectImageInputNominalRange::Finite(range);
    }
    let changed = definition
        .prepare_image_inputs(
            &author,
            &ports,
            EffectProcessorInputClock::Clip,
            Some(&first),
        )
        .unwrap();
    assert_eq!(first.provider_revision(), changed.provider_revision());
    assert_ne!(first.ports(), changed.ports());
    let a = program(std::slice::from_ref(&author), &[first]).unwrap();
    let b = program(std::slice::from_ref(&author), &[changed]).unwrap();
    assert_ne!(a.dependency_identity(), b.dependency_identity());
    let mut session = EffectExecutionSession::default();
    // Both declared source requests lie outside the finite nominal interval.
    execute(&a, author.id, &counts, &mut session);
    execute(&b, author.id, &counts, &mut session);
    assert_eq!(selections.load(Ordering::SeqCst), 1);
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 1);
}

#[test]
fn selected_layout_remains_a_dependency_when_zero_time_has_no_emitted_image() {
    let counts = Arc::new(Counts::default());
    let key = format!(
        "test.image-zero-topology.{}",
        mondrian_core::EffectId::new()
    );
    let factory = image_factory(&counts);
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Conditional named source",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_image_input_processor_factory(
            Box::new([]),
            Arc::new(|_, context, _| {
                Ok((context.time != TimelineTime::ZERO).then(|| serde_json::json!({})))
            }),
            Arc::new(move |_| Ok(factory.clone())),
            std::mem::size_of::<Factory>(),
        ),
    )
    .unwrap();
    let author = EffectNode::new(EffectType::External(key));
    let selected = effect_definition(&author.effect_type).unwrap();
    let first = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    let changed = selected
        .prepare_image_inputs(
            &author,
            &[port("Other"), port("Right")],
            EffectProcessorInputClock::Clip,
            Some(&first),
        )
        .unwrap();
    let a = program(std::slice::from_ref(&author), &[first]).unwrap();
    let b = program(std::slice::from_ref(&author), &[changed]).unwrap();
    assert!(a.evaluate(TimelineTime::ZERO).unwrap().graph().is_identity());
    assert!(b.evaluate(TimelineTime::ZERO).unwrap().graph().is_identity());
    assert_ne!(a.dependency_identity(), b.dependency_identity());
    assert!(a
        .input_for_named_processor(a.named_image_input_binding(author.id).unwrap())
        .is_some());
    execute(
        &a,
        author.id,
        &counts,
        &mut EffectExecutionSession::default(),
    );
}

#[derive(Debug)]
struct ZeroSource;
impl EffectFloatProcessorFactory for ZeroSource {
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NoImage
    }
    fn alpha_contract(&self) -> EffectAlphaContract {
        EffectAlphaContract::SOURCE_FLOAT
    }
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn storage(
        &self,
        _: EffectFloatProcessorSizing,
    ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
        EffectFloatProcessorStorage::new(
            std::mem::size_of::<ZeroSource>(),
            std::mem::size_of::<ZeroSource>(),
        )
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        Ok(Box::new(ZeroSource))
    }
}
impl EffectFloatProcessorInstance for ZeroSource {
    fn process(
        &mut self,
        output: &mut EffectFloatFrame,
        _: &serde_json::Value,
        _: i64,
        control: &mut EffectProcessorControl<'_>,
        _: &mut EffectProcessorResources<'_>,
    ) -> std::result::Result<Option<EffectProcessorFeedback>, EffectProcessorInvocationError> {
        assert!(!control.resolves_named_processor_inputs());
        output.pixels_mut().fill([2.5, -0.25, 1.75, 1.]);
        Ok(None)
    }
}

#[test]
fn explicit_zero_connections_remain_a_real_noimage_producer() {
    let key = format!(
        "test.image-zero-connections.{}",
        mondrian_core::EffectId::new()
    );
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "No connections",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Nondeterministic,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_image_input_processor_factory(
            Box::new([]),
            Arc::new(|_, _, _| Ok(Some(serde_json::json!({})))),
            Arc::new(|_| Ok(Arc::new(ZeroSource))),
            std::mem::size_of::<ZeroSource>(),
        ),
    )
    .unwrap();
    let author = EffectNode::new(EffectType::External(key));
    let definition = effect_definition(&author.effect_type).unwrap();
    let layout = definition
        .prepare_image_inputs(&author, &[], EffectProcessorInputClock::Clip, None)
        .unwrap();
    let program = program(std::slice::from_ref(&author), &[layout]).unwrap();
    assert!(program.named_image_input_binding(author.id).is_none());
    let graph = program.evaluate(TimelineTime::ZERO).unwrap();
    assert!(!graph.requires_source_image());
    assert!(!graph.requires_processor_input_service());
    let output = EffectExecutionSession::default()
        .generate_compiled_rgba_f32(
            staging().extent(),
            format(ColorFrameAlpha::StraightFloat),
            ImageSampling::UNIT_SQUARE,
            &graph,
            0,
            &mut EffectProcessorControl::uncancelled(),
        )
        .unwrap();
    assert_eq!(output.pixels(), &[[2.5, -0.25, 1.75, 1.]]);
}

#[test]
fn missing_duplicate_foreign_and_replaced_definition_layouts_refuse() {
    let counts = Arc::new(Counts::default());
    let selections = Arc::new(AtomicUsize::new(0));
    let key = format!("test.image-guard.{}", mondrian_core::EffectId::new());
    register_effect_definition(definition(&counts, &selections, &key)).unwrap();
    let author = EffectNode::new(EffectType::External(key));
    let selected = effect_definition(&author.effect_type).unwrap();
    let layout = selected
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    assert!(program(std::slice::from_ref(&author), &[]).is_err());
    assert!(program(
        std::slice::from_ref(&author),
        &[layout.clone(), layout.clone()]
    )
    .is_err());
    let foreign = EffectNode::new(author.effect_type.clone());
    assert!(program(&[foreign], std::slice::from_ref(&layout)).is_err());
    assert!(selected
        .prepare_image_inputs(
            &author,
            &[port("same"), port("same")],
            EffectProcessorInputClock::Clip,
            None
        )
        .is_err());
    assert!(selected
        .prepare_image_inputs(
            &author,
            &[port("only_one")],
            EffectProcessorInputClock::Clip,
            None
        )
        .is_err());
    // Even re-registering the same factory Arc changes the Definition authority.
    register_effect_definition(selected.as_ref().clone()).unwrap();
    assert!(program(std::slice::from_ref(&author), std::slice::from_ref(&layout)).is_err());
    let current = effect_definition(&author.effect_type).unwrap();
    let replacement = current
        .prepare_image_inputs(
            &author,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            Some(&layout),
        )
        .unwrap();
    assert_ne!(layout.provider_revision(), replacement.provider_revision());
    assert!(program(&[author], &[replacement]).is_ok());
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn named_prefix_retains_original_snapshot_and_does_not_call_waiting_or_later_builders() {
    let counts = Arc::new(Counts::default());
    let time = TimelineTime::new(3, 8).unwrap();
    let prefix_key = format!("test.image-prefix.{}", mondrian_core::EffectId::new());
    let named_key = format!("test.image-waiting.{}", mondrian_core::EffectId::new());
    let later_key = format!("test.image-later.{}", mondrian_core::EffectId::new());
    let prefix_op = CustomEffectProcessorBinding::new_f32(Arc::new(|frame, params, _| {
        let red = params["red"].as_f64().unwrap() as f32;
        for pixel in frame.pixels_mut() {
            pixel[0] = red;
        }
        Ok(())
    }));
    let graph_key = prefix_key.clone();
    register_effect_definition(EffectDefinition::new(&prefix_key, "Prefix", Default::default(), EffectColorDomainContract::SCENE_LINEAR)
        .with_execution_contract(EffectExecutionContract { execution_modes: EffectExecutionModes::CPU_F32, determinism: EffectDeterminism::Nondeterministic, roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame, ..EffectExecutionContract::IDENTITY })
        .with_graph_builder(Arc::new(move |effect, context, graph| {
            graph.append_unary(EffectRenderOp::Custom {
                key: graph_key.clone(), params: serde_json::json!({"red": effect.params["red"].as_f64().unwrap() + context.time.to_f64()}),
                cache_key: None, cache_policy: EffectCachePolicy::Uncacheable, processor: Some(prefix_op.clone()),
            });
            Ok(())
        }))).unwrap();
    let mock = image_factory(&counts);
    let waiting = EffectDefinition::new(
        &named_key,
        "Waiting named source",
        Default::default(),
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Nondeterministic,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        ..EffectExecutionContract::IDENTITY
    })
    .with_image_input_processor_factory(
        Box::new([]),
        Arc::new(move |_, context, _| {
            assert_ne!(
                context.time, time,
                "waiting builder executed inside its own input"
            );
            Ok(Some(serde_json::json!({})))
        }),
        Arc::new(move |_| Ok(mock.clone())),
        std::mem::size_of::<Factory>(),
    );
    register_effect_definition(waiting).unwrap();
    register_effect_definition(
        EffectDefinition::new(
            &later_key,
            "Later",
            Default::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract::IDENTITY)
        .with_graph_builder(Arc::new(move |_, context, _| {
            assert_ne!(
                context.time, time,
                "downstream builder executed inside upstream input"
            );
            Ok(())
        })),
    )
    .unwrap();
    let mut before = EffectNode::new(EffectType::External(prefix_key));
    before.params = serde_json::json!({"red": 3.0});
    let named = EffectNode::new(EffectType::External(named_key));
    let later = EffectNode::new(EffectType::External(later_key));
    let selected = effect_definition(&named.effect_type).unwrap();
    let layout = selected
        .prepare_image_inputs(
            &named,
            &input_ports(),
            EffectProcessorInputClock::Clip,
            None,
        )
        .unwrap();
    let a = program(
        &[before.clone(), named.clone(), later.clone()],
        std::slice::from_ref(&layout),
    )
    .unwrap();
    before.params = serde_json::json!({"red": 8.0});
    let b = program(&[before, named.clone(), later], &[layout]).unwrap();
    let old = a.named_image_input_binding(named.id).unwrap();
    assert!(b.input_for_named_processor(old).is_none());
    for (owner, red) in [(&a, 3.0), (&b, 8.0)] {
        let proof = owner.named_image_input_binding(named.id).unwrap();
        let graph = owner.input_for_named_processor(proof).unwrap().evaluate(time).unwrap();
        let input = staging();
        let result = apply_compiled_effect_graph_rgba_f32(input.view(), &graph, 91).unwrap();
        assert_eq!(result.pixels()[0][0], red + time.to_f64() as f32);
    }
    assert_eq!(counts.prepares.load(Ordering::SeqCst), 0);
}
