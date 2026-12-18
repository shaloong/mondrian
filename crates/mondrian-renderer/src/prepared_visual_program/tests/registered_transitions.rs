use super::*;
use mondrian_core::automation::{InterpolationType, PropertyBag, PropertyDescriptor};
use mondrian_core::{SampleAspectRatio, WorkingColorSpace};
use mondrian_effects::{
    instantiate_video_transition_definition, EffectAlphaContract, EffectEvalContext,
    EffectExtensionContract, EffectFloatProcessorFactory, EffectFloatProcessorInputRole,
    EffectFloatProcessorPreparation, EffectFloatProcessorSizing, EffectFloatProcessorStorage,
    EffectProcessorOccurrenceKind, EffectTransitionEvalContext,
};

#[derive(Debug)]
struct Declaration;

impl EffectFloatProcessorFactory for Declaration {
    fn feedback_budget_bytes(&self) -> usize {
        0
    }
    fn input_role(&self) -> EffectFloatProcessorInputRole {
        EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(2).unwrap())
    }
    fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
        EffectProcessorOccurrenceKind::VideoTransition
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
        EffectFloatProcessorStorage::new(64, 64)
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut mondrian_effects::EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn mondrian_effects::EffectFloatProcessorInstance>> {
        panic!("visual preparation must not create native instances")
    }
}

fn fixture(capture_bytes: usize) -> (Sequence, Arc<AtomicU64>) {
    let key = format!("test.visual.transition.{}", VideoTransitionId::new());
    let calls = Arc::new(AtomicU64::new(0));
    let seen = calls.clone();
    let mut properties = PropertyBag::default();
    properties
        .define(PropertyDescriptor::try_new("gain", "Gain", PropertyValue::Double(0.25)).unwrap());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Prepared Transition",
            properties,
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
            Arc::new(move |author, context| {
                seen.fetch_add(1, Ordering::SeqCst);
                assert_ne!(
                    author.params.get("panic"),
                    Some(&serde_json::Value::Bool(true)),
                    "provider callback failure"
                );
                if author.params.get("capture_context") == Some(&serde_json::Value::Bool(true)) {
                    let frame = context.effect.frame_context.unwrap();
                    return Ok(serde_json::json!({
                        "time": context.effect.time,
                        "rate": frame.frame_rate(),
                        "range": frame.available_range(),
                        "geometry": frame.project_geometry(),
                        "space": context.effect.working_color_space,
                        "elapsed": context.progress.elapsed,
                        "duration": context.progress.duration,
                        "inputs": context.input_ranges,
                        "gain": author.properties.evaluate("gain", context.effect.time),
                    }));
                }
                serde_json::to_value(author.properties.evaluate("gain", context.effect.time))
                    .map_err(|e| e.to_string())
            }),
            Arc::new(Declaration),
            capture_bytes,
        )
        .with_extension_contract(EffectExtensionContract::new("fixture-1")),
    )
    .unwrap();
    let mut sequence = Sequence::new("registered Transition owner");
    // An explicit odd grid keeps the exact overflow oracle independent of
    // project defaults: the hidden handle cannot become representable merely
    // because an even frame-period denominator cancels the numerator overflow.
    sequence.settings.frame_rate = Rational::new(7, 1);
    sequence.settings.resolution = Resolution { width: 4, height: 2 };
    sequence.video_tracks.clear();
    let rate = sequence.time_base();
    let mut track = Track::new_video("V1");
    let left =
        Clip::new_solid_color(AssetId::new(), Color::BLACK, tt(0, rate), tt(10, rate)).unwrap();
    let right =
        Clip::new_solid_color(AssetId::new(), Color::WHITE, tt(10, rate), tt(10, rate)).unwrap();
    let mut transition = VideoTransition::cross_dissolve(
        left.id,
        right.id,
        TimelineTimeRange::new(tt(8, rate), tt(4, rate)).unwrap(),
    );
    let author = instantiate_video_transition_definition(
        &key,
        Some(EffectProjectGeometry::new(4, 2, SampleAspectRatio::SQUARE).unwrap()),
    )
    .unwrap();
    transition.transition_type = VideoTransitionType::External { definition_id: key };
    transition.properties = author.properties;
    transition.params = author.params;
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    sequence.video_tracks.push(track);
    sequence.video_transitions.push(transition);
    (sequence, calls)
}

fn context(sequence: &Sequence) -> EffectTransitionEvalContext {
    let range = sequence.video_transitions[0].sequence_range;
    EffectTransitionEvalContext {
        effect: EffectEvalContext {
            time: range.start,
            working_color_space: WorkingColorSpace::LinearRec709,
            frame_context: Some(
                EffectFrameContext::new(
                    sequence.settings.frame_rate,
                    EffectProjectGeometry::new(4, 2, SampleAspectRatio::SQUARE).unwrap(),
                    range,
                )
                .unwrap(),
            ),
        },
        progress: mondrian_core::timeline_data::FlatTransitionProgress {
            elapsed: TimelineTime::ZERO,
            duration: range.duration,
        },
        input_ranges: [range; 2],
    }
}

#[test]
fn prepared_transition_reuses_frozen_schedule_author_and_keeps_ordered_consumer_closed() {
    let (sequence, calls) = fixture(0);
    let program = prepare_stable(&sequence);
    let id = sequence.video_transitions[0].id;
    let evaluator = program.video_transition_evaluator(id).unwrap();
    let (_, author) = program.schedule().video_transition_definitions().next().unwrap();
    assert!(Arc::ptr_eq(evaluator.author_snapshot(), author));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "preparation must not lower frame parameters"
    );
    assert!(program
        .preflight_frame(9)
        .unwrap_err()
        .to_string()
        .contains("ordered native input consumer"));
    assert!(program.preflight_frame(0).is_ok());

    let placement = TimelineClipExecutionRef {
        sequence_id: sequence.id,
        sequence_revision: sequence.revision,
        clip_id: sequence.video_transitions[0].left,
        clip_time: tt(9, sequence.time_base()),
        endpoint: TimelineClipEndpointContext::TransitionLeft { transition_id: id },
    };
    let input = crate::evaluate_prepared_transition_input_elements_uncached(
        &program,
        placement,
        tt(9, sequence.time_base()),
        sequence.time_base(),
    )
    .unwrap();
    assert!(
        matches!(input.as_slice(), [TimelineRenderPlanElement::SolidColor(p)] if p.placement == placement)
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "input planning never calls the waiting provider"
    );
    assert_eq!(
        evaluator.evaluate(context(&sequence)).unwrap(),
        serde_json::to_value(PropertyValue::Double(0.25)).unwrap()
    );
}

#[test]
fn prepared_transition_author_edit_changes_origin_without_changing_factory_revision() {
    let (mut sequence, _) = fixture(0);
    let id = sequence.video_transitions[0].id;
    let first = prepare_stable(&sequence);
    sequence.video_transitions[0]
        .properties
        .write_value(
            "gain",
            TimelineTime::ZERO,
            PropertyValue::Double(0.75),
            InterpolationType::Linear,
        )
        .unwrap();
    let second = prepare_stable(&sequence);
    let old = first.video_transition_evaluator(id).unwrap();
    let new = second.video_transition_evaluator(id).unwrap();
    let time = tt(-3, sequence.time_base());
    let old_input = old.binding().named_inputs().unwrap();
    let new_input = new.binding().named_inputs().unwrap();
    assert!(
        second.transition_input_placement_at(old_input, 0, time).is_err(),
        "same author ID and factory revision cannot borrow a foreign compiled origin"
    );
    assert!(first.transition_input_placement_at(new_input, 1, time).is_err());
    assert!(first.transition_input_placement_at(old_input, 2, time).is_err());
    let selected = first.transition_input_placement_at(old_input, 1, time).unwrap();
    assert_eq!(selected.clip_id, sequence.video_transitions[0].right);
    assert_eq!(
        first.schedule().clip_to_sequence_time(selected, selected.clip_time).unwrap(),
        time
    );
    assert_eq!(old.binding().revision(), new.binding().revision());
    assert!(!old
        .binding()
        .named_inputs()
        .unwrap()
        .shares_origin(new.binding().named_inputs().unwrap()));
    assert_eq!(
        old.evaluate(context(&sequence)).unwrap(),
        serde_json::to_value(PropertyValue::Double(0.25)).unwrap()
    );
    assert_eq!(
        new.evaluate(context(&sequence)).unwrap(),
        serde_json::to_value(PropertyValue::Double(0.75)).unwrap()
    );
}

#[test]
fn registered_transition_payload_participates_in_original_visual_cache_admission() {
    let capture = 512 * 1024;
    let (sequence, _) = fixture(capture);
    with_stable_effect_registry(|| {
        let program = PreparedVisualProgram::prepare(&sequence).ok()?;
        let bytes = program.retained_bytes_estimate();
        assert!(bytes > capture);
        let mut cache = PreparedVisualProgramCache::with_config(
            PreparedVisualProgramCacheConfig::new(2, capture - 1),
        );
        let unretained = cache.prepare(&sequence).ok()?;
        assert_eq!(unretained.retained_bytes_estimate(), bytes);
        assert_eq!(cache.diagnostics().entries, 0);
        assert_eq!(cache.diagnostics().rejected_residency, 1);
        cache.reconfigure(PreparedVisualProgramCacheConfig::new(2, bytes));
        let retained = cache.prepare(&sequence).ok()?;
        assert_eq!(retained.retained_bytes_estimate(), bytes);
        assert_eq!(cache.diagnostics().entries, 1);
        Some(())
    });
}

#[test]
fn invalid_or_quarantined_transition_refuses_before_endpoint_source_work() {
    let (mut sequence, calls) = fixture(0);
    let id = sequence.video_transitions[0].id;
    sequence.video_transitions[0].properties.define(
        PropertyDescriptor::try_new("extra", "Unexpected", PropertyValue::Double(0.)).unwrap(),
    );
    let invalid = prepare_stable(&sequence);
    assert!(invalid.video_transition_evaluator(id).is_err());
    assert!(invalid.ensure_transition_input_definition_ready(id).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let (mut sequence, calls) = fixture(0);
    let id = sequence.video_transitions[0].id;
    sequence.video_transitions[0].params["panic"] = true.into();
    let program = prepare_stable(&sequence);
    let evaluator = program.video_transition_evaluator(id).unwrap();
    assert!(evaluator.evaluate(context(&sequence)).is_err());
    let after_failure = calls.load(Ordering::SeqCst);
    assert!(program.video_transition_evaluator(id).is_err());
    assert!(program.ensure_transition_input_definition_ready(id).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), after_failure);
}

#[test]
fn registered_frame_plan_keeps_original_progress_clocks_metadata_and_binding() {
    let (mut sequence, calls) = fixture(0);
    sequence.settings.frame_rate = Rational::new(30000, 1001);
    sequence.settings.color.working_color_space = WorkingColorSpace::LinearRec2020;
    let author = &mut sequence.video_transitions[0];
    author.params["capture_context"] = true.into();
    let id = author.id;
    let range = author.sequence_range;
    let elapsed = TimelineTime::new(1001, 120000).unwrap();
    let time = range.start.checked_add(elapsed).unwrap();
    let ranges = [
        TimelineTimeRange::new(tt(-23, Rational::new(1, 7)), tt(3, Rational::new(1, 11))).unwrap(),
        TimelineTimeRange::new(tt(900, Rational::new(1, 7)), tt(5, Rational::new(1, 3))).unwrap(),
    ];
    assert!(ranges.iter().all(|range| !range.contains(time).unwrap()));
    let program = prepare_stable(&sequence);
    // Subsequent author edits cannot become a second frame-parameter authority.
    sequence.video_transitions[0]
        .properties
        .write_value(
            "gain",
            TimelineTime::ZERO,
            PropertyValue::Double(0.75),
            InterpolationType::Linear,
        )
        .unwrap();
    let seed = -919073; // Explicit opaque seed, deliberately unrelated to the frame coordinate.
    let plan = program.evaluate_registered_transition_at(id, time, seed, ranges).unwrap();
    let layer = plan.composite_layer(mondrian_core::ColorFrameAlpha::StraightFloat);
    let original = program.video_transition_evaluator(id).unwrap();
    assert!(layer
        .evaluator
        .binding()
        .named_inputs()
        .unwrap()
        .shares_origin(original.binding().named_inputs().unwrap()));
    assert!(Arc::ptr_eq(
        layer.evaluator.author_snapshot(),
        original.author_snapshot()
    ));
    assert_eq!(layer.sequence_time, time);
    assert_eq!(layer.frame_seed, seed);
    assert_eq!(
        *layer.params,
        serde_json::json!({
            "time": time,
            "rate": sequence.settings.frame_rate,
            "range": range,
            "geometry": EffectProjectGeometry::new(4, 2, SampleAspectRatio::SQUARE).unwrap(),
            "space": sequence.settings.color.working_color_space,
            "elapsed": elapsed,
            "duration": range.duration,
            "inputs": ranges,
            "gain": PropertyValue::Double(0.25),
        })
    );
    let second = program.evaluate_registered_transition_at(id, time, seed + 1, ranges).unwrap();
    let second = second.composite_layer(mondrian_core::ColorFrameAlpha::StraightFloat);
    assert!(layer
        .evaluator
        .binding()
        .named_inputs()
        .unwrap()
        .shares_origin(second.evaluator.binding().named_inputs().unwrap()));
    assert_eq!(second.frame_seed, seed + 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(
        program.preflight_time(time).is_err(),
        "source-owner gate is still explicit"
    );
}

#[test]
fn registered_frame_plan_refuses_inactive_or_foreign_occurrences_without_callbacks() {
    let (sequence, calls) = fixture(0);
    let id = sequence.video_transitions[0].id;
    let range = sequence.video_transitions[0].sequence_range;
    let program = prepare_stable(&sequence);
    for (id, time) in [
        (id, range.start.checked_sub(range.duration).unwrap()),
        (id, range.end().unwrap()),
        (VideoTransitionId::new(), range.start),
    ] {
        assert!(program.evaluate_registered_transition_at(id, time, 41, [range; 2]).is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn registered_frame_plan_does_not_project_an_unrequested_endpoint_clock() {
    let (mut sequence, calls) = fixture(0);
    let grid = sequence.time_base();
    // The left placement's visible ten-frame author interval is representable,
    // but its hidden Transition handle at frame eleven would overflow.
    sequence.video_tracks[0].clips[0].clip_time_in = tt(i64::MAX - 10, grid);
    let id = sequence.video_transitions[0].id;
    let range = sequence.video_transitions[0].sequence_range;
    let program = prepare_stable(&sequence);
    let time = tt(11, grid);
    let items = program.schedule().flat_visual_items_at(time).unwrap();
    assert!(
        matches!(items.as_slice(), [mondrian_core::timeline_data::FlatVisualItem::Transition(t)]
        if matches!(t.inputs, mondrian_core::timeline_data::FlatVideoTransitionInputs::Deferred { .. })),
        "ordinary semantic planning must not project an unrequested endpoint"
    );
    assert_eq!(
        program.schedule().video_transition_range(id).unwrap(),
        range
    );
    let render = crate::evaluate_prepared_visual_program(
        &program,
        crate::TimelineEvaluationRequest::analysis(FramePosition::new(11, grid)),
    )
    .unwrap();
    let [crate::TimelineRenderPlanElement::RegisteredTransition(plan)] = render.elements.as_slice()
    else {
        panic!("ordinary Timeline compiler must retain the named operation")
    };
    let layer = plan.composite_layer(mondrian_core::ColorFrameAlpha::StraightFloat);
    assert_eq!(layer.frame_seed, render.position.frame);
    assert!(std::ptr::eq(
        layer.evaluator,
        program.video_transition_evaluator(id).unwrap()
    ));
    assert!(plan.retained_bytes_estimate() >= std::mem::size_of_val(plan.as_ref()));
    assert_eq!(layer.sequence_time, time);
    assert_eq!(
        *layer.params,
        serde_json::to_value(PropertyValue::Double(0.25)).unwrap()
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "only the original parameter builder runs"
    );
    // Metadata planning does not turn that failed endpoint clock into absence
    // or grant permission to materialize it.
    assert!(program
        .transition_input_placement_at(layer.evaluator.binding().named_inputs().unwrap(), 0, time,)
        .is_err());
}

#[test]
fn nominal_transition_inputs_follow_frozen_output_uses_without_mapping_clip_clocks() {
    let (mut sequence, calls) = fixture(0);
    let grid = sequence.time_base();
    sequence.video_tracks[0].clips[0].clip_time_in = tt(i64::MAX - 10, grid);
    let id = sequence.video_transitions[0].id;
    let program = prepare_stable(&sequence);
    let expected = [
        TimelineTimeRange::new(tt(0, grid), tt(12, grid)).unwrap(),
        TimelineTimeRange::new(tt(8, grid), tt(12, grid)).unwrap(),
    ];
    assert_eq!(
        program.schedule().transition_input_nominal_ranges(id).unwrap(),
        expected
    );
    sequence.video_transitions[0].sequence_range =
        TimelineTimeRange::new(tt(7, grid), tt(6, grid)).unwrap();
    assert_eq!(
        program.schedule().transition_input_nominal_ranges(id).unwrap(),
        expected,
        "later author edits cannot change a producer's frozen nominal output contract"
    );
    assert!(program
        .schedule()
        .transition_input_nominal_ranges(VideoTransitionId::new())
        .is_err());
    let time = tt(11, grid);
    let t = program.schedule().flat_visual_items_at(time).unwrap();
    let [mondrian_core::timeline_data::FlatVisualItem::Transition(t)] = t.as_slice() else {
        panic!("original transition")
    };
    assert_eq!(
        t.inputs.clip_ids(),
        [
            sequence.video_transitions[0].left,
            sequence.video_transitions[0].right,
        ]
    );
    assert!(
        t.inputs.evaluated().is_none(),
        "deferred does not mean absent"
    );
    let binding = program
        .video_transition_evaluator(id)
        .unwrap()
        .binding()
        .named_inputs()
        .unwrap();
    assert_eq!(
        program.validate_transition_input_binding(binding).unwrap(),
        id
    );
    let sources = program
        .schedule()
        .transition_source_clips(id)
        .unwrap()
        .map(|(clip_id, _)| clip_id)
        .collect::<Vec<_>>();
    assert_eq!(sources, t.inputs.clip_ids());
    let backdrop = crate::evaluate_prepared_registered_transition_backdrop_uncached(
        &program, binding, time, grid,
    )
    .unwrap();
    assert!(
        backdrop.is_empty(),
        "the original Track has no lower stack; no endpoint clock is needed"
    );
    let original_boundary = program.transition_input_placement_at(binding, 0, tt(0, grid)).unwrap();
    assert!(crate::evaluate_prepared_transition_backdrop_elements_uncached(
        &program, original_boundary, time, grid).unwrap().is_empty(),
        "the existing placement API must not evaluate its boundary Clip at the requested backdrop time");
    let foreign = prepare_stable(&sequence);
    assert!(
        foreign.validate_transition_input_binding(binding).is_err(),
        "equal author IDs cannot replace the original compiled binding"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "nominal metadata does not run parameters or DSP"
    );
}
